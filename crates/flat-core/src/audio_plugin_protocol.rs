#![forbid(unsafe_code)]
//! Wire format shared by the mixer and the isolated mock plugin process.
use crate::AudioPluginFormat;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    io::{BufRead, Read},
    path::Path,
};

pub const MAX_AUDIO_PLUGIN_PARAMS: usize = 128;
pub const MIN_AUDIO_PLUGIN_EDITOR_WIDTH: u32 = 160;
pub const MAX_AUDIO_PLUGIN_EDITOR_WIDTH: u32 = 4096;
pub const MIN_AUDIO_PLUGIN_EDITOR_HEIGHT: u32 = 120;
pub const MAX_AUDIO_PLUGIN_EDITOR_HEIGHT: u32 = 2160;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioPluginParamDescriptor {
    pub id: String,
    pub name: String,
    pub min: f64,
    pub max: f64,
    pub default_value: f64,
    pub value: f64,
    pub unit: String,
}

#[derive(Debug, Clone, PartialEq, Copy, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase", try_from = "String")]
pub enum AudioPluginEditorMode {
    Floating,
    Embedded,
}

#[derive(Debug, Clone, PartialEq, Copy, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "lowercase", deny_unknown_fields)]
pub enum AudioPluginEditorState {
    Closed,
    Floating { width: u32, height: u32 },
    Embedded { width: u32, height: u32 },
    Unsupported,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioPluginParamSnapshot {
    pub param: AudioPluginParamDescriptor,
    pub state_b64: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    Ok,
    Hello {
        protocol_version: u16,
    },
    State {
        state_b64: String,
    },
    Processed {
        seq: u64,
        frames: u32,
    },
    Params {
        params: Vec<AudioPluginParamDescriptor>,
    },
    Editor {
        editor: AudioPluginEditorState,
    },
}

impl TryFrom<String> for AudioPluginEditorMode {
    type Error = &'static str;
    fn try_from(mode: String) -> Result<Self, Self::Error> {
        match mode.as_str() {
            "floating" => Ok(Self::Floating),
            "embedded" => Ok(Self::Embedded),
            _ => Err("Invalid audio plugin editor mode"),
        }
    }
}
impl AudioPluginParamDescriptor {
    fn valid(&self) -> bool {
        valid_id(&self.id, 64)
            && !self.name.is_empty()
            && self.name.len() <= 128
            && self.unit.len() <= 32
            && !self
                .name
                .chars()
                .chain(self.unit.chars())
                .any(char::is_control)
            && self.min < self.max
            && (self.max - self.min).is_finite()
            && (self.min..=self.max).contains(&self.value)
            && (self.min..=self.max).contains(&self.default_value)
    }
}
impl AudioPluginEditorState {
    fn valid_wire(self) -> bool {
        match self {
            Self::Unavailable => false,
            Self::Floating { width, height } | Self::Embedded { width, height } => {
                (MIN_AUDIO_PLUGIN_EDITOR_WIDTH..=MAX_AUDIO_PLUGIN_EDITOR_WIDTH).contains(&width)
                    && (MIN_AUDIO_PLUGIN_EDITOR_HEIGHT..=MAX_AUDIO_PLUGIN_EDITOR_HEIGHT)
                        .contains(&height)
            }
            _ => true,
        }
    }
}

pub const PROTOCOL_VERSION: u16 = 1;
pub const MAX_RPC_LINE_BYTES: usize = 270_336;
pub const MAX_STATE_B64_BYTES: usize = 262_144;
pub const SHM_HEADER_BYTES: usize = 48;
pub const MAX_SEQ: u64 = 9_007_199_254_740_991;

pub fn valid_id(id: &str, max: usize) -> bool {
    id.len() <= max
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

pub fn valid_state(state: &str) -> bool {
    if state.len() > MAX_STATE_B64_BYTES || state.len() & 3 != 0 {
        return false;
    }
    let body = state.trim_end_matches('=');
    if !body
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"+/".contains(&b))
    {
        return false;
    }
    match state.len() - body.len() {
        0 => true,
        1 => body.ends_with([
            'A', 'E', 'I', 'M', 'Q', 'U', 'Y', 'c', 'g', 'k', 'o', 's', 'w', '0', '4', '8',
        ]),
        2 => body.ends_with(['A', 'Q', 'g', 'w']),
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    Parse,
    Request,
    Method,
    Params,
    Internal,
    Version,
    Unavailable,
    Loaded,
    Unloaded,
    Ring,
    Input,
    Output,
    EditorUnsupported,
}
use Fault::*;
impl Fault {
    fn pair(self) -> Value {
        let (code, message) = match self {
            Parse => (-32700, "PARSE_ERROR"),
            Request => (-32600, "INVALID_REQUEST"),
            Method => (-32601, "METHOD_NOT_FOUND"),
            Params => (-32602, "INVALID_PARAMS"),
            Internal => (-32603, "INTERNAL_ERROR"),
            Version => (-32001, "VERSION_MISMATCH"),
            Unavailable => (-32002, "PLUGIN_UNAVAILABLE"),
            Loaded => (-32003, "ALREADY_LOADED"),
            Unloaded => (-32004, "PLUGIN_NOT_LOADED"),
            Ring => (-32005, "RING_INVALID"),
            Input => (-32006, "NON_FINITE_INPUT"),
            EditorUnsupported => (-32008, "EDITOR_UNSUPPORTED"),
            Output => (-32007, "NON_FINITE_OUTPUT"),
        };
        json!({ "code":code,"message":message })
    }
    pub fn fatal(self) -> bool {
        !matches!(
            self,
            EditorUnsupported | Method | Params | Unavailable | Loaded | Unloaded
        )
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", deny_unknown_fields)]
pub enum Call {
    Hello {
        protocol_version: u16,
    },
    LoadPlugin {
        plugin_id: String,
        format: AudioPluginFormat,
        shm_path: String,
        sample_rate: u32,
        channels: u16,
        block_frames: u32,
    },
    UnloadPlugin {},
    SetParam {
        param_id: String,
        value: f64,
    },
    ListParams {},
    OpenEditor {
        mode: AudioPluginEditorMode,
    },
    CloseEditor {},
    GetEditorState {},
    GetState {},
    SetState {
        state_b64: String,
    },
    ProcessBlock {
        seq: u64,
        frames: u32,
    },
    Ping {},
    Shutdown {},
}

pub fn read_frame(reader: &mut impl BufRead) -> Result<Option<Vec<u8>>, Fault> {
    let mut line = Vec::new();
    if reader
        .take((MAX_RPC_LINE_BYTES + 2) as u64)
        .read_until(b'\n', &mut line)
        .map_err(|_| Internal)?
        == 0
    {
        return Ok(None);
    }
    if line.pop() != Some(b'\n') {
        return Err(Parse);
    }
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    if line.is_empty() || line.len() > MAX_RPC_LINE_BYTES || line.contains(&b'\r') {
        return Err(Parse);
    }
    Ok(Some(line))
}

// Inspect keys in the original frame, including escaped spellings. Syntax and
// numeric range are checked independently so parse errors always take priority.
pub(crate) fn unique_members(bytes: &[u8]) -> bool {
    let mut stack = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'{' | b'[' => {
                if stack.len() == 16 {
                    return false;
                }
                stack.push(HashSet::<String>::new())
            }
            b'}' | b']' => {
                stack.pop();
            }
            b'"' => {
                let start = i;
                i += 1;
                while bytes[i] != b'"' {
                    if bytes[i] == b'\\' {
                        i += 1
                    }
                    i += 1
                }
                let end = i;
                while bytes.get(i + 1).is_some_and(u8::is_ascii_whitespace) {
                    i += 1
                }
                if bytes.get(i + 1) == Some(&b':') {
                    let key =
                        serde_json::from_slice(&bytes[start..=end]).expect("validated JSON string");
                    if !stack.last_mut().unwrap().insert(key) {
                        return false;
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    true
}

type Rejection = (Option<u64>, Fault);
fn envelope(line: &[u8], expected: u64, size: usize) -> Result<Value, Rejection> {
    let v: Value = serde_json::from_slice(line).map_err(|e| {
        (
            None,
            if e.to_string().starts_with("recursion limit") {
                Request
            } else {
                Parse
            },
        )
    })?;
    let id = v["id"].as_u64().filter(|n| (1..=MAX_SEQ).contains(n));
    if id != Some(expected)
        || v["jsonrpc"] != "2.0"
        || v.as_object().is_none_or(|o| o.len() != size)
        || !unique_members(line)
    {
        return Err((id, Request));
    }
    Ok(v)
}

pub fn decode_call(line: &[u8], expected: u64, capacity: Option<u32>) -> Result<Call, Rejection> {
    let mut v = envelope(line, expected, 4)?;
    let fail = |f| (Some(expected), f);
    let method = v["method"].as_str().ok_or(fail(Request))?;
    if v.get("params").is_none() || (expected == 1) != (method == "Hello") {
        return Err(fail(Request));
    }
    match method {
        "Hello" | "Shutdown" | "Ping" => {}
        "LoadPlugin" => {
            if capacity.is_some() {
                return Err(fail(Loaded));
            }
        }
        "ListParams" | "GetEditorState" | "OpenEditor" | "CloseEditor" | "GetState"
        | "SetState" | "UnloadPlugin" | "SetParam" | "ProcessBlock" => {
            if capacity.is_none() {
                return Err(fail(Unloaded));
            }
        }
        _ => return Err(fail(Method)),
    }
    if !v["params"].is_object() {
        return Err(fail(Params));
    }
    let obj = v.as_object_mut().unwrap();
    obj.remove("jsonrpc");
    obj.remove("id");
    let call = serde_json::from_value(v).map_err(|_| fail(Params))?;
    match &call {
        Call::Hello { protocol_version } if *protocol_version != PROTOCOL_VERSION => {
            Err(fail(Version))
        }
        Call::LoadPlugin {
            plugin_id,
            shm_path,
            sample_rate,
            channels,
            block_frames,
            ..
        } if !valid_id(plugin_id, 128)
            || !valid_path(shm_path)
            || ShmPcmHeader::new(*sample_rate, *channels, *block_frames, 0, 0).is_err() =>
        {
            Err(fail(Params))
        }
        Call::SetParam { param_id, value } if !valid_id(param_id, 64) || !value.is_finite() => {
            Err(fail(Params))
        }
        Call::SetState { state_b64 } if !valid_state(state_b64) => Err(fail(Params)),
        Call::ProcessBlock { seq, frames }
            if !(1..=MAX_SEQ).contains(seq)
                || !(1..=capacity.unwrap_or_default()).contains(frames) =>
        {
            Err(fail(Params))
        }
        _ => Ok(call),
    }
}

fn valid_path(s: &str) -> bool {
    s.len() <= 4096
        && Path::new(s).is_absolute()
        && !s.starts_with("//")
        && !s.starts_with("\\\\")
        && !s.chars().any(char::is_control)
        && !s.split(['/', '\\']).any(|c| matches!(c, "." | ".."))
}

fn frame(v: Value) -> Result<Vec<u8>, Fault> {
    let mut bytes = serde_json::to_vec(&v).map_err(|_| Internal)?;
    if bytes.len() > MAX_RPC_LINE_BYTES {
        return Err(Internal);
    }
    bytes.push(b'\n');
    Ok(bytes)
}
impl Call {
    pub fn encode(&self, id: u64) -> Result<Vec<u8>, Fault> {
        if !(1..=MAX_SEQ).contains(&id) {
            return Err(Request);
        }
        let mut v = json!(self);
        v["jsonrpc"] = json!("2.0");
        v["id"] = json!(id);
        frame(v)
    }

    fn legacy(&self, state: &str) -> Result<Reply, Fault> {
        Ok(match self {
            Self::Hello { .. } => Reply::Hello {
                protocol_version: PROTOCOL_VERSION,
            },
            Self::GetState {} => Reply::State {
                state_b64: state.into(),
            },
            Self::ProcessBlock { seq, frames } => Reply::Processed {
                seq: *seq,
                frames: *frames,
            },
            Self::ListParams {}
            | Self::OpenEditor { .. }
            | Self::CloseEditor {}
            | Self::GetEditorState {} => return Err(Internal),
            _ => Reply::Ok,
        })
    }
    fn checked_result(&self, reply: &Reply) -> Result<Value, Fault> {
        use AudioPluginEditorMode as Mode;
        use AudioPluginEditorState as Editor;
        match (self, reply) {
            (Self::ListParams {}, Reply::Params { params })
                if params.len() <= MAX_AUDIO_PLUGIN_PARAMS
                    && params.iter().all(AudioPluginParamDescriptor::valid)
                    && params.windows(2).all(|p| p[0].id < p[1].id) =>
            {
                Ok(json!({"params":params}))
            }
            (_, Reply::Editor { editor })
                if editor.valid_wire()
                    && matches!(
                        (self, editor),
                        (Self::GetEditorState {}, _)
                            | (Self::CloseEditor {}, Editor::Closed)
                            | (
                                Self::OpenEditor {
                                    mode: Mode::Floating
                                },
                                Editor::Floating { .. }
                            )
                            | (
                                Self::OpenEditor {
                                    mode: Mode::Embedded
                                },
                                Editor::Embedded { .. }
                            )
                    ) =>
            {
                Ok(json!({"editor":editor}))
            }
            (Self::GetState {}, Reply::State { state_b64 }) if valid_state(state_b64) => {
                Ok(json!({"state_b64":state_b64}))
            }
            (_, Reply::Hello { protocol_version }) if self.legacy("")? == *reply => {
                Ok(json!({"protocol_version":protocol_version}))
            }
            (_, Reply::Processed { seq, frames }) if self.legacy("")? == *reply => {
                Ok(json!({"seq":seq,"frames":frames}))
            }
            (_, Reply::Ok) if self.legacy("")? == *reply => Ok(json!({"ok":true})),
            _ => Err(Internal),
        }
    }
    pub fn reply_with(&self, id: u64, reply: &Reply) -> Result<Vec<u8>, Fault> {
        if !(1..=MAX_SEQ).contains(&id) {
            return Err(Request);
        }
        let result = self.checked_result(reply)?;
        frame(json!({"jsonrpc":"2.0","id":id,"result":result}))
    }
    pub fn reply(&self, id: u64, state: &str) -> Result<Vec<u8>, Fault> {
        self.reply_with(id, &self.legacy(state)?)
    }
    pub fn validate_reply(&self, id: u64, line: &[u8]) -> Result<(), Fault> {
        self.decode_reply(id, line).map(drop)
    }
    pub fn decode_reply(&self, id: u64, line: &[u8]) -> Result<Reply, Fault> {
        if line.len() > MAX_RPC_LINE_BYTES {
            return Err(Request);
        }
        let v = envelope(line, id, 3).map_err(|(_, fault)| match self {
            Self::ListParams {}
            | Self::GetEditorState {}
            | Self::OpenEditor { .. }
            | Self::CloseEditor {} => Request,
            _ => fault,
        })?;
        if let Some(error) = v.get("error") {
            return Err([
                Parse,
                Request,
                Method,
                Params,
                Internal,
                Version,
                Unavailable,
                Loaded,
                Unloaded,
                Ring,
                Input,
                Output,
                EditorUnsupported,
            ]
            .into_iter()
            .find(|f| {
                f.pair() == *error
                    && (*f != EditorUnsupported
                        || matches!(self, Self::OpenEditor { .. } | Self::CloseEditor {}))
            })
            .unwrap_or(Request));
        }

        let result = &v["result"];
        let reply = match self {
            Self::ListParams {} => {
                let rows = result["params"].as_array().ok_or(Request)?;
                if result.as_object().is_none_or(|o| o.len() != 1)
                    || rows.len() > MAX_AUDIO_PLUGIN_PARAMS
                    || !rows.iter().all(Value::is_object)
                {
                    return Err(Request);
                }
                let params: Vec<AudioPluginParamDescriptor> =
                    serde_json::from_value(result["params"].clone()).map_err(|_| Request)?;
                let reply = Reply::Params { params };
                self.checked_result(&reply).map_err(|_| Request)?;
                return Ok(reply);
            }
            Self::OpenEditor { .. } | Self::CloseEditor {} | Self::GetEditorState {} => {
                Reply::Editor {
                    editor: serde_json::from_value(result["editor"].clone())
                        .map_err(|_| Request)?,
                }
            }
            _ => self.legacy(result["state_b64"].as_str().unwrap_or_default())?,
        };
        if self.checked_result(&reply).map_err(|_| Request)? != *result {
            return Err(Request);
        }
        Ok(reply)
    }
}
pub fn error_reply(id: Option<u64>, f: Fault) -> Result<Vec<u8>, Fault> {
    frame(json!({"jsonrpc":"2.0","id":id,"error":f.pair()}))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShmPcmHeader {
    pub magic: [u8; 4],
    pub version: u16,
    pub header_len: u16,
    pub sample_rate: u32,
    pub channels: u16,
    pub reserved: u16,
    pub block_frames: u32,
    pub flags: u32,
    pub seq: u64,
    pub in_offset: u64,
    pub out_offset: u64,
}
impl ShmPcmHeader {
    pub fn new(
        sample_rate: u32,
        channels: u16,
        block_frames: u32,
        seq: u64,
        flags: u32,
    ) -> Result<Self, Fault> {
        if !(8000..=192000).contains(&sample_rate)
            || !(1..=8).contains(&channels)
            || !(1..=8192).contains(&block_frames)
            || seq > MAX_SEQ
            || flags > 2
            || (flags == 0) != (seq == 0)
        {
            return Err(Ring);
        }
        // Validated geometry bounds a bank to 262144 bytes.
        let bank = u64::from(channels) * u64::from(block_frames) * 4;
        let in_offset = SHM_HEADER_BYTES as u64 + seq % 2 * bank;
        Ok(Self {
            magic: *b"FSPH",
            version: PROTOCOL_VERSION,
            header_len: 48,
            sample_rate,
            channels,
            reserved: 0,
            block_frames,
            flags,
            seq,
            in_offset,
            out_offset: in_offset + 2 * bank,
        })
    }
    pub fn file_len(self) -> u64 {
        48 + 16 * u64::from(self.channels) * u64::from(self.block_frames)
    }
    pub fn at(self, seq: u64, flags: u32) -> Result<Self, Fault> {
        Self::new(
            self.sample_rate,
            self.channels,
            self.block_frames,
            seq,
            flags,
        )
    }
    pub fn encode(self) -> [u8; 48] {
        let mut b = [0; 48];
        b[..4].copy_from_slice(&self.magic);
        b[4..6].copy_from_slice(&self.version.to_le_bytes());
        b[6..8].copy_from_slice(&self.header_len.to_le_bytes());
        b[8..12].copy_from_slice(&self.sample_rate.to_le_bytes());
        b[12..14].copy_from_slice(&self.channels.to_le_bytes());
        b[14..16].copy_from_slice(&self.reserved.to_le_bytes());
        b[16..20].copy_from_slice(&self.block_frames.to_le_bytes());
        b[20..24].copy_from_slice(&self.flags.to_le_bytes());
        b[24..32].copy_from_slice(&self.seq.to_le_bytes());
        b[32..40].copy_from_slice(&self.in_offset.to_le_bytes());
        b[40..48].copy_from_slice(&self.out_offset.to_le_bytes());
        b
    }
    pub fn decode(b: [u8; 48]) -> Self {
        Self {
            magic: b[..4].try_into().unwrap(),
            version: u16::from_le_bytes(b[4..6].try_into().unwrap()),
            header_len: u16::from_le_bytes(b[6..8].try_into().unwrap()),
            sample_rate: u32::from_le_bytes(b[8..12].try_into().unwrap()),
            channels: u16::from_le_bytes(b[12..14].try_into().unwrap()),
            reserved: u16::from_le_bytes(b[14..16].try_into().unwrap()),
            block_frames: u32::from_le_bytes(b[16..20].try_into().unwrap()),
            flags: u32::from_le_bytes(b[20..24].try_into().unwrap()),
            seq: u64::from_le_bytes(b[24..32].try_into().unwrap()),
            in_offset: u64::from_le_bytes(b[32..40].try_into().unwrap()),
            out_offset: u64::from_le_bytes(b[40..48].try_into().unwrap()),
        }
    }
}
pub fn encode_pcm(samples: &[f32]) -> Vec<u8> {
    samples.iter().flat_map(|v| v.to_le_bytes()).collect()
}
pub fn decode_pcm(bytes: &[u8], failure: Fault) -> Result<Vec<f32>, Fault> {
    if bytes.len() & 3 != 0 {
        return Err(Ring);
    }
    bytes
        .chunks_exact(4)
        .map(|b| {
            let sample = f32::from_le_bytes(b.try_into().unwrap());
            sample.is_finite().then_some(sample).ok_or(failure)
        })
        .collect()
}

#[test]
fn load_rejects_object_plugin_format() {
    let mut request = json!({
        "jsonrpc": "2.0", "id": 2, "method": "LoadPlugin",
        "params": {
            "plugin_id": "mock.gain", "format": "vst3",
            "shm_path": std::env::current_dir().unwrap().join("test.shm"),
            "sample_rate": 48000, "channels": 2, "block_frames": 256
        }
    });
    assert!(decode_call(request.to_string().as_bytes(), 2, None).is_ok());
    request["params"]["format"] = json!({"vst3": null});
    let (id, fault) = decode_call(request.to_string().as_bytes(), 2, None).unwrap_err();
    assert_eq!(id, Some(2));
    assert_eq!(
        fault.pair(),
        json!({"code": -32602, "message": "INVALID_PARAMS"})
    );
}
