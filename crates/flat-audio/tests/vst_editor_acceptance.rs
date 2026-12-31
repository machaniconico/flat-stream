#![forbid(unsafe_code)]

use flat_audio::{
    AudioMixer, AudioPluginControlError as ControlError, AudioPluginControls,
    AudioPluginEditorMode as Mode, AudioPluginEditorState as Editor, AudioPluginHostOptions,
    AudioPluginParamDescriptor as Descriptor, AudioPluginParamSnapshot, AudioPluginSlotState,
};
use flat_core::{
    audio_plugin_protocol::{Call, Fault, Reply, MAX_RPC_LINE_BYTES, MAX_STATE_B64_BYTES},
    AudioPluginFormat, AudioPluginSlot, AudioSourceConfig, AudioSourceKind, BusRouting, DspPreset,
};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, ExitStatus, Stdio},
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant},
};

const HOST: &str = env!("CARGO_BIN_EXE_flat_vst_host");
const WAIT: Duration = Duration::from_secs(5);
const OK: &str = r#"{"ok":true}"#;
const PARSE: (i32, &str) = (-32700, "PARSE_ERROR");
const PARAMS: (i32, &str) = (-32602, "INVALID_PARAMS");
const NOT_LOADED: (i32, &str) = (-32004, "PLUGIN_NOT_LOADED");
const SENTINEL: [u8; 4] = 0x7fc0_0000_u32.to_le_bytes();

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        for _ in 0..16 {
            let path = std::env::temp_dir().join(format!(
                "flat-vst-editor-s7-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match builder.create(&path) {
                Ok(()) => return Self(path),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(err) => panic!("could not create {}: {err}", path.display()),
            }
        }
        panic!("could not allocate private test directory");
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn until<T>(mut check: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(value) = check() {
            return value;
        }
        assert!(start.elapsed() < WAIT, "transition did not complete in 5s");
        thread::sleep(Duration::from_millis(2));
    }
}

// Compare these known JSON objects independent of member order, retaining duplicate detection.
// The audio crate has no JSON dependency. All expected leaf tokens in this harness are literals.
fn object(text: &str) -> BTreeMap<&str, &str> {
    let text = text
        .trim()
        .strip_prefix('{')
        .unwrap()
        .strip_suffix('}')
        .unwrap();
    let mut fields = BTreeMap::new();
    if text.trim().is_empty() {
        return fields;
    }
    let (mut start, mut colon, mut depth) = (0, None, 0);
    let (mut quoted, mut escaped) = (false, false);
    for (index, byte) in text.bytes().chain([b',']).enumerate() {
        if quoted {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                quoted = false;
            }
            continue;
        }
        match byte {
            b'"' => quoted = true,
            b'{' | b'[' => depth += 1,
            b'}' | b']' => depth -= 1,
            b':' if depth == 0 && colon.is_none() => colon = Some(index),
            b',' if depth == 0 => {
                let sep = colon.take().expect("missing JSON member");
                let key = text[start..sep].trim();
                assert!(fields.insert(key, text[sep + 1..index].trim()).is_none());
                start = index + 1;
            }
            _ => {}
        }
    }
    assert_eq!(start, text.len() + 1, "unterminated JSON member");
    fields
}

struct Rpc {
    child: Child,
    stdin: Option<ChildStdin>,
    replies: Receiver<Vec<u8>>,
    next: u64,
}

impl Rpc {
    fn spawn() -> Self {
        let mut child = Command::new(HOST)
            .arg("--stdio")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let (tx, replies) = mpsc::channel();
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut bytes = Vec::new();
                if !matches!(reader.read_until(b'\n', &mut bytes), Ok(n) if n > 0) {
                    break;
                }
                if tx.send(bytes).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            stdin,
            replies,
            next: 1,
        }
    }

    fn send(&mut self, bytes: &[u8]) {
        let stdin = self.stdin.as_mut().unwrap();
        stdin.write_all(bytes).unwrap();
        stdin.flush().unwrap();
    }

    fn frame(id: u64, method: &str, params: &str) -> String {
        format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"{method}","params":{params}}}"#)
    }

    fn request(&mut self, method: &str, params: &str) -> u64 {
        let id = self.next;
        self.next += 1;
        self.send(format!("{}\n", Self::frame(id, method, params)).as_bytes());
        id
    }

    fn reply(&self, id: Option<u64>, member: &str, expected: &str) {
        let bytes = self.replies.recv_timeout(WAIT).expect("missing RPC reply");
        assert_eq!(bytes.last(), Some(&b'\n'));
        assert!(bytes.len() <= MAX_RPC_LINE_BYTES + 2);
        let reply = std::str::from_utf8(&bytes).unwrap();
        let fields = object(reply);
        assert_eq!(fields.len(), 3, "{reply}");
        assert_eq!(fields[r#""jsonrpc""#], r#""2.0""#);
        assert_eq!(
            fields[r#""id""#],
            id.map_or_else(|| "null".into(), |id| id.to_string())
        );
        assert_eq!(object(fields[member]), object(expected));
    }

    fn error(&self, id: Option<u64>, (code, message): (i32, &str)) {
        self.reply(
            id,
            r#""error""#,
            &format!(r#"{{"code":{code},"message":"{message}"}}"#),
        );
    }

    fn ok(&mut self, method: &str, params: &str, result: &str) {
        let id = self.request(method, params);
        self.reply(Some(id), r#""result""#, result);
    }

    fn rejection(&mut self, method: &str, params: &str, error: (i32, &str)) {
        let id = self.request(method, params);
        self.error(Some(id), error);
    }

    fn hello(&mut self) {
        self.ok(
            "Hello",
            r#"{"protocol_version":1}"#,
            r#"{"protocol_version":1}"#,
        );
    }

    fn exit(&mut self, success: bool) {
        let status: ExitStatus = until(|| self.child.try_wait().unwrap());
        assert_eq!(status.success(), success, "{status}");
        assert!(
            matches!(
                self.replies.recv_timeout(WAIT),
                Err(mpsc::RecvTimeoutError::Disconnected)
            ),
            "unexpected reply after exit"
        );
    }

    fn shutdown(&mut self) {
        self.ok("Shutdown", "{}", OK);
        self.exit(true);
    }
}

impl Drop for Rpc {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Clone, Copy)]
struct Geometry {
    rate: u32,
    channels: u16,
    frames: u32,
}

const STEREO: Geometry = Geometry {
    rate: 48_000,
    channels: 2,
    frames: 480,
};

impl Geometry {
    fn bank(self) -> usize {
        4 * self.frames as usize * usize::from(self.channels)
    }

    fn offsets(self, seq: u64) -> (usize, usize) {
        let bank = (seq % 2) as usize;
        (48 + bank * self.bank(), 48 + (2 + bank) * self.bank())
    }

    fn header(self, seq: u64, flags: u32) -> [u8; 48] {
        let (input, output) = self.offsets(seq);
        let mut header = [0; 48];
        header[0..4].copy_from_slice(b"FSPH");
        header[4..6].copy_from_slice(&1_u16.to_le_bytes());
        header[6..8].copy_from_slice(&48_u16.to_le_bytes());
        header[8..12].copy_from_slice(&self.rate.to_le_bytes());
        header[12..14].copy_from_slice(&self.channels.to_le_bytes());
        header[16..20].copy_from_slice(&self.frames.to_le_bytes());
        header[20..24].copy_from_slice(&flags.to_le_bytes());
        header[24..32].copy_from_slice(&seq.to_le_bytes());
        header[32..40].copy_from_slice(&(input as u64).to_le_bytes());
        header[40..48].copy_from_slice(&(output as u64).to_le_bytes());
        header
    }

    fn create(self, path: &Path) -> Vec<u8> {
        let mut bytes = vec![0; 48 + 4 * self.bank()];
        bytes[..48].copy_from_slice(&self.header(0, 0));
        fs::write(path, &bytes).unwrap();
        bytes
    }

    fn load(self, path: &Path, plugin: &str, format: &str) -> String {
        let path = path
            .to_str()
            .unwrap()
            .replace('\\', "\\\\")
            .replace('"', "\\\"");
        let Self {
            rate,
            channels,
            frames,
        } = self;
        format!(
            r#"{{"plugin_id":"{plugin}","format":"{format}","shm_path":"{path}","sample_rate":{rate},"channels":{channels},"block_frames":{frames}}}"#
        )
    }

    fn publish(self, bytes: &mut [u8], seq: u64, samples: &[f32]) {
        let (input, output) = self.offsets(seq);
        for (index, sample) in samples.iter().enumerate() {
            let offset = index * 4;
            bytes[input + offset..input + offset + 4]
                .copy_from_slice(&sample.to_bits().to_le_bytes());
            bytes[output + offset..output + offset + 4].copy_from_slice(&SENTINEL);
        }
        bytes[..48].copy_from_slice(&self.header(seq, 1));
    }

    fn exchange(self, rpc: &mut Rpc, path: &Path, seq: u64, samples: &[f32]) -> Vec<f32> {
        let params = block(seq, samples.len() as u32 / u32::from(self.channels));
        let mut before = fs::read(path).unwrap();
        self.publish(&mut before, seq, samples);
        fs::write(path, &before).unwrap();
        rpc.ok("ProcessBlock", &params, &params);
        let after = fs::read(path).unwrap();
        assert_eq!(before.len(), after.len());
        assert_eq!(after[..48], self.header(seq, 2));
        let (_, output) = self.offsets(seq);
        let end = output + samples.len() * 4;
        assert_eq!(after[48..output], before[48..output]);
        assert_eq!(after[end..], before[end..]);
        after[output..end]
            .chunks_exact(4)
            .map(|bytes| f32::from_le_bytes(bytes.try_into().unwrap()))
            .collect()
    }
}

fn block(seq: u64, frames: u32) -> String {
    format!(r#"{{"seq":{seq},"frames":{frames}}}"#)
}

fn slot(id: &str, plugin_id: &str) -> AudioPluginSlot {
    AudioPluginSlot {
        id: id.into(),
        plugin_id: plugin_id.into(),
        name: id.into(),
        format: AudioPluginFormat::Vst3,
        enabled: true,
        bypass_on_error: true,
        state_b64: None,
    }
}

fn source(id: &str, plugin_chain: Vec<AudioPluginSlot>) -> AudioSourceConfig {
    AudioSourceConfig {
        kind: AudioSourceKind::Virtual,
        dsp_preset: DspPreset::Off,
        limiter_enabled: false,
        buses: BusRouting::all(),
        record_tracks: 0b11,
        plugin_chain,
        ..AudioSourceConfig::new(id, id)
    }
}

fn options(root: &Path, executable: &Path) -> AudioPluginHostOptions {
    AudioPluginHostOptions {
        executable: Some(executable.into()),
        temp_root: root.into(),
        block_timeout: Duration::from_millis(100),
        max_auto_restarts: 3,
        initial_backoff: Duration::from_millis(60),
        max_backoff: Duration::from_millis(150),
        cooldown: Duration::from_millis(250),
    }
}

const UNSUPPORTED: (i32, &str) = (-32008, "EDITOR_UNSUPPORTED");
const GAIN_MINUS_12: &str = "RlMzR8AoAAAAAAAA";
const GAIN_ZERO: &str = "RlMzRwAAAAAAAAAA";
const GAIN_SIX: &str = "RlMzR0AYAAAAAAAA";
const MIX_QUARTER: &str = "RlMzTT/QAAAAAAAA";
const MIX_ONE: &str = "RlMzTT/wAAAAAAAA";
const FLOATING: Editor = Editor::Floating {
    width: 640,
    height: 480,
};
const EMBEDDED: Editor = Editor::Embedded {
    width: 480,
    height: 320,
};
const INPUT: [f32; 4] = [0.125, -0.25, 0.375, -0.5];

fn gain(value: f64) -> Descriptor {
    Descriptor {
        id: "gain_db".into(),
        name: "Gain".into(),
        min: -24.0,
        max: 24.0,
        default_value: 0.0,
        value,
        unit: "dB".into(),
    }
}

fn mix(value: f64) -> Descriptor {
    Descriptor {
        id: "mix".into(),
        name: "Mix".into(),
        min: 0.0,
        max: 1.0,
        default_value: 1.0,
        value,
        unit: String::new(),
    }
}

impl Rpc {
    fn connect() -> Self {
        let mut child = Self::spawn();
        child.hello();
        child
    }

    fn load(&mut self, root: &Temp, ring: &str, plugin: &str) -> PathBuf {
        let path = root.0.join(ring);
        STEREO.create(&path);
        self.ok("LoadPlugin", &STEREO.load(&path, plugin, "vst3"), OK);
        path
    }

    fn typed(&mut self, method: &str, params: &str, call: Call, expected: Reply) {
        let id = self.request(method, params);
        let bytes = self
            .replies
            .recv_timeout(WAIT)
            .expect("missing typed reply");
        let line = bytes.strip_suffix(b"\n").expect("unframed typed reply");
        assert_eq!(call.decode_reply(id, line), Ok(expected));
    }

    fn params(&mut self, params: Vec<Descriptor>) {
        self.typed(
            "ListParams",
            "{}",
            Call::ListParams {},
            Reply::Params { params },
        );
    }

    fn set(&mut self, id: &str, value: &str) {
        self.ok("SetParam", &param_json(id, value), OK);
    }

    fn check_state(&mut self, state: &str) {
        self.ok("GetState", "{}", &state_json(state));
    }

    fn restore(&mut self, state: &str) {
        self.ok("SetState", &state_json(state), OK);
    }

    fn editor(&mut self, editor: Editor) {
        self.typed(
            "GetEditorState",
            "{}",
            Call::GetEditorState {},
            Reply::Editor { editor },
        );
    }

    fn open(&mut self, mode: Mode, editor: Editor) {
        let params = match mode {
            Mode::Floating => r#"{"mode":"floating"}"#,
            Mode::Embedded => r#"{"mode":"embedded"}"#,
        };
        self.typed(
            "OpenEditor",
            params,
            Call::OpenEditor { mode },
            Reply::Editor { editor },
        );
        self.editor(editor);
    }

    fn close(&mut self) {
        self.typed(
            "CloseEditor",
            "{}",
            Call::CloseEditor {},
            Reply::Editor {
                editor: Editor::Closed,
            },
        );
        self.editor(Editor::Closed);
    }
}

fn param_json(id: &str, value: &str) -> String {
    format!(r#"{{"param_id":"{id}","value":{value}}}"#)
}

fn state_json(state: &str) -> String {
    format!(r#"{{"state_b64":"{state}"}}"#)
}

fn assert_gain(output: &[f32], db: f32) {
    assert_eq!(output.len(), INPUT.len());
    let scalar = 10.0_f32.powf(db / 20.0);
    for (&actual, input) in output.iter().zip(INPUT) {
        let expected = input * scalar;
        assert!(
            (actual - expected).abs() < 1e-6,
            "{actual} != {expected} at {db} dB"
        );
    }
}

#[test]
fn rpc_lists_exact_parameter_descriptors_for_loaded_mocks() {
    let root = Temp::new();
    let mut rpc = Rpc::connect();
    rpc.rejection("ListParams", "{}", NOT_LOADED);
    for (ring, plugin, descriptors) in [
        ("gain", "mock.gain", vec![gain(0.0)]),
        ("mix", "mock.stateful", vec![mix(1.0)]),
        ("invert", "mock.invert", vec![]),
    ] {
        rpc.load(&root, ring, plugin);
        rpc.params(descriptors.clone());
        rpc.rejection("ListParams", r#"{"extra":true}"#, PARAMS);
        rpc.params(descriptors);
        rpc.ok("UnloadPlugin", "{}", OK);
        rpc.rejection("ListParams", "{}", NOT_LOADED);
    }
    rpc.shutdown();
}

#[test]
fn rpc_set_param_validates_per_plugin_without_mutating_on_rejection() {
    let root = Temp::new();
    let mut rpc = Rpc::connect();
    let ring = rpc.load(&root, "gain", "mock.gain");
    for (seq, (wire, value)) in [("-24", -24.0), ("24", 24.0), ("-12", -12.0)]
        .into_iter()
        .enumerate()
    {
        rpc.set("gain_db", wire);
        rpc.params(vec![gain(value)]);
        assert_gain(
            &STEREO.exchange(&mut rpc, &ring, seq as u64 + 1, &INPUT),
            value as f32,
        );
    }
    for (id, value) in [
        ("gain_db", "-24.01"),
        ("gain_db", "24.01"),
        ("mix", "0.25"),
        ("unknown", "1"),
        ("bad id", "1"),
        ("gain_db", r#""-12""#),
        ("gain_db", "null"),
    ] {
        rpc.check_state(GAIN_MINUS_12);
        rpc.params(vec![gain(-12.0)]);
        rpc.rejection("SetParam", &param_json(id, value), PARAMS);
        rpc.check_state(GAIN_MINUS_12);
        rpc.params(vec![gain(-12.0)]);
    }
    rpc.set("gain_db", "6");
    rpc.params(vec![gain(6.0)]);
    rpc.check_state(GAIN_SIX);
    rpc.ok("UnloadPlugin", "{}", OK);

    rpc.load(&root, "mix", "mock.stateful");
    for (wire, value) in [("0", 0.0), ("1", 1.0), ("0.25", 0.25)] {
        rpc.set("mix", wire);
        rpc.params(vec![mix(value)]);
    }
    for (id, value) in [
        ("mix", "-0.01"),
        ("mix", "1.01"),
        ("gain_db", "0"),
        ("unknown", "0"),
    ] {
        rpc.check_state(MIX_QUARTER);
        rpc.params(vec![mix(0.25)]);
        rpc.rejection("SetParam", &param_json(id, value), PARAMS);
        rpc.check_state(MIX_QUARTER);
        rpc.params(vec![mix(0.25)]);
    }
    rpc.set("mix", "1");
    rpc.params(vec![mix(1.0)]);
    rpc.check_state(MIX_ONE);

    rpc.request("SetParam", &param_json("mix", "1e400"));
    rpc.error(None, PARSE);
    rpc.exit(false);
}

#[test]
fn rpc_state_round_trips_canonical_params_and_preserves_legacy_blobs() {
    let root = Temp::new();
    let mut rpc = Rpc::connect();
    rpc.load(&root, "gain-a", "mock.gain");
    rpc.set("gain_db", "-12");
    rpc.check_state(GAIN_MINUS_12);
    rpc.set("gain_db", "-0.0");
    rpc.check_state(GAIN_ZERO);
    rpc.params(vec![gain(0.0)]);
    rpc.shutdown();

    let mut rpc = Rpc::connect();
    let ring = rpc.load(&root, "gain-b", "mock.gain");
    rpc.open(Mode::Floating, FLOATING);
    rpc.restore(GAIN_MINUS_12);
    rpc.check_state(GAIN_MINUS_12);
    rpc.params(vec![gain(-12.0)]);
    assert_gain(&STEREO.exchange(&mut rpc, &ring, 1, &INPUT), -12.0);
    for invalid in [MIX_QUARTER, "RlMzR0A5AAAAAAAA", "RlMzR4AAAAAAAAAA"] {
        rpc.rejection("SetState", &state_json(invalid), PARAMS);
        rpc.check_state(GAIN_MINUS_12);
        rpc.params(vec![gain(-12.0)]);
    }
    rpc.restore(GAIN_ZERO);
    rpc.check_state(GAIN_ZERO);
    rpc.params(vec![gain(0.0)]);
    assert_gain(&STEREO.exchange(&mut rpc, &ring, 2, &INPUT), 0.0);
    rpc.set("gain_db", "6");
    rpc.restore("");
    rpc.check_state("");
    rpc.params(vec![gain(0.0)]);
    assert_gain(&STEREO.exchange(&mut rpc, &ring, 3, &INPUT), 0.0);
    rpc.editor(FLOATING);
    rpc.shutdown();

    let mut rpc = Rpc::connect();
    rpc.load(&root, "mix-a", "mock.stateful");
    rpc.set("mix", "0.25");
    rpc.check_state(MIX_QUARTER);
    rpc.set("mix", "1");
    rpc.check_state(MIX_ONE);
    rpc.shutdown();

    let mut rpc = Rpc::connect();
    rpc.load(&root, "mix-b", "mock.stateful");
    rpc.open(Mode::Embedded, EMBEDDED);
    for (state, value) in [(MIX_ONE, 1.0), (MIX_QUARTER, 0.25)] {
        rpc.restore(state);
        rpc.check_state(state);
        rpc.params(vec![mix(value)]);
        rpc.editor(EMBEDDED);
    }
    let max = "A".repeat(MAX_STATE_B64_BYTES);
    for opaque in ["Zg==", max.as_str()] {
        rpc.set("mix", "0.25");
        rpc.restore(opaque);
        rpc.check_state(opaque);
        rpc.params(vec![mix(1.0)]);
        rpc.editor(EMBEDDED);
    }
    for invalid in [format!("{max}AAAA"), "Z!==".into()] {
        rpc.rejection("SetState", &state_json(&invalid), PARAMS);
        rpc.check_state(&max);
        rpc.params(vec![mix(1.0)]);
    }
    rpc.set("mix", "0.25");
    rpc.check_state(MIX_QUARTER);
    rpc.restore("");
    rpc.check_state("");
    rpc.params(vec![mix(1.0)]);
    rpc.editor(EMBEDDED);
    rpc.shutdown();
}

#[test]
fn rpc_editor_modes_are_idempotent_and_unload_clears_instance() {
    let root = Temp::new();
    let mut rpc = Rpc::connect();
    for plugin in ["mock.gain", "mock.stateful"] {
        rpc.load(&root, &format!("{plugin}-first"), plugin);
        rpc.editor(Editor::Closed);
        rpc.open(Mode::Floating, FLOATING);
        rpc.open(Mode::Floating, FLOATING);
        rpc.open(Mode::Embedded, EMBEDDED);
        rpc.open(Mode::Embedded, EMBEDDED);
        for invalid in [
            r#"{"mode":1}"#,
            r#"{"mode":{"floating":null}}"#,
            r#"{"mode":"Floating"}"#,
            r#"{"mode":"floating","extra":true}"#,
        ] {
            rpc.rejection("OpenEditor", invalid, PARAMS);
            rpc.editor(EMBEDDED);
        }
        rpc.rejection("CloseEditor", r#"{"extra":true}"#, PARAMS);
        rpc.rejection("GetEditorState", r#"{"extra":true}"#, PARAMS);
        rpc.close();
        rpc.close();
        rpc.open(Mode::Floating, FLOATING);
        rpc.ok("UnloadPlugin", "{}", OK);
        for (method, params) in [
            ("OpenEditor", r#"{"mode":"floating"}"#),
            ("CloseEditor", "{}"),
            ("GetEditorState", "{}"),
        ] {
            rpc.rejection(method, params, NOT_LOADED);
        }
        rpc.load(&root, &format!("{plugin}-second"), plugin);
        rpc.editor(Editor::Closed);
        rpc.ok("UnloadPlugin", "{}", OK);
    }
    rpc.load(&root, "invert", "mock.invert");
    rpc.editor(Editor::Unsupported);
    rpc.rejection("OpenEditor", r#"{"mode":"floating"}"#, UNSUPPORTED);
    rpc.rejection("CloseEditor", "{}", UNSUPPORTED);
    rpc.editor(Editor::Unsupported);
    rpc.ok("Ping", "{}", OK);
    rpc.shutdown();
}

fn result_frame(result: &str) -> String {
    format!(r#"{{"id":7,"jsonrpc":"2.0","result":{result}}}"#)
}

fn descriptor_json(id: &str) -> String {
    format!(
        r#"{{"id":"{id}","name":"Gain","min":-24,"max":24,"default_value":0,"value":0,"unit":"dB"}}"#
    )
}

fn list_json(rows: &[String]) -> String {
    format!(r#"{{"params":[{}]}}"#, rows.join(","))
}

#[test]
fn typed_reply_codec_rejects_unbounded_or_malformed_control_payloads() {
    let list = Call::ListParams {};
    let rows: Vec<_> = (0..128)
        .map(|index| descriptor_json(&format!("p{index:03}")))
        .collect();
    let descriptors: Vec<_> = (0..128)
        .map(|index| Descriptor {
            id: format!("p{index:03}"),
            ..gain(0.0)
        })
        .collect();
    let valid = Reply::Params {
        params: descriptors.clone(),
    };
    let wire = result_frame(&list_json(&rows));
    assert_eq!(list.decode_reply(7, wire.as_bytes()), Ok(valid.clone()));
    assert_eq!(list.validate_reply(7, wire.as_bytes()), Ok(()));
    let encoded = list.reply_with(7, &valid).unwrap();
    assert_eq!(encoded.last(), Some(&b'\n'));
    assert_eq!(list.decode_reply(7, encoded.trim_ascii_end()), Ok(valid));
    assert_eq!(
        list.reply_with(0, &Reply::Params { params: vec![] }),
        Err(Fault::Request)
    );

    let mut too_many = rows;
    too_many.push(descriptor_json("p128"));
    let row = descriptor_json("gain_db");
    let mut invalid_lists = vec![
        list_json(&too_many),
        list_json(&[descriptor_json("z"), descriptor_json("a")]),
        list_json(&[row.clone(), row.clone()]),
        list_json(&[descriptor_json("bad id")]),
        list_json(&[descriptor_json(&"x".repeat(65))]),
        r#"{"params":{}}"#.into(),
        r#"{"params":[],"extra":true}"#.into(),
        r#"{"ok":true}"#.into(),
        r#"{}"#.into(),
    ];
    for invalid in [
        row.replace("Gain", &"é".repeat(65)),
        row.replace("Gain", r#"Gain\u000A"#),
        row.replace("Gain", ""),
        row.replace("dB", &"é".repeat(17)),
        row.replace("dB", r#"d\u0000B"#),
        row.replace(r#""value":0"#, r#""value":1e400"#),
        row.replace(r#""value":0"#, r#""value":"NaN""#),
        row.replace(r#""value":0"#, r#""value":25"#),
        row.replace(r#""default_value":0"#, r#""default_value":-25"#),
        row.replace(r#""min":-24"#, r#""min":25"#),
        row.replace(r#""min":-24"#, r#""min":24"#),
        row.replace("-24", "-1e308")
            .replace(r#""max":24"#, r#""max":1e308"#),
        row.replace(r#","unit":"dB""#, ""),
        row.replace(r#""unit":"dB""#, r#""unit":"dB","extra":0"#),
        row.replace(r#""unit":"dB""#, r#""unit":"dB","unit":"dB""#),
    ] {
        invalid_lists.push(list_json(&[invalid]));
    }
    for result in invalid_lists {
        let frame = result_frame(&result);
        assert_eq!(
            list.decode_reply(7, frame.as_bytes()),
            Err(Fault::Request),
            "{result}"
        );
        assert_eq!(
            list.validate_reply(7, frame.as_bytes()),
            Err(Fault::Request),
            "{result}"
        );
    }
    let mut oversized = descriptors;
    oversized.push(Descriptor {
        id: "p128".into(),
        ..gain(0.0)
    });
    for params in [
        oversized,
        vec![gain(0.0), gain(0.0)],
        vec![gain(f64::NAN)],
        vec![gain(f64::INFINITY)],
        vec![gain(25.0)],
        vec![Descriptor {
            name: "bad\nname".into(),
            ..gain(0.0)
        }],
    ] {
        assert_eq!(
            list.reply_with(7, &Reply::Params { params }),
            Err(Fault::Internal)
        );
    }
    assert_eq!(list.reply_with(7, &Reply::Ok), Err(Fault::Internal));

    let open = Call::OpenEditor {
        mode: Mode::Floating,
    };
    let embedded = Call::OpenEditor {
        mode: Mode::Embedded,
    };
    let close = Call::CloseEditor {};
    let state = Call::GetEditorState {};
    for (call, tag, w, h, editor) in [
        (
            &open,
            "floating",
            160,
            120,
            Editor::Floating {
                width: 160,
                height: 120,
            },
        ),
        (
            &open,
            "floating",
            4096,
            2160,
            Editor::Floating {
                width: 4096,
                height: 2160,
            },
        ),
        (
            &embedded,
            "embedded",
            160,
            2160,
            Editor::Embedded {
                width: 160,
                height: 2160,
            },
        ),
        (
            &embedded,
            "embedded",
            4096,
            120,
            Editor::Embedded {
                width: 4096,
                height: 120,
            },
        ),
    ] {
        let raw = result_frame(&format!(
            r#"{{"editor":{{"state":"{tag}","width":{w},"height":{h}}}}}"#
        ));
        let reply = Reply::Editor { editor };
        for endpoint in [call, &state] {
            assert_eq!(endpoint.decode_reply(7, raw.as_bytes()), Ok(reply.clone()));
            assert_eq!(endpoint.validate_reply(7, raw.as_bytes()), Ok(()));
            let encoded = endpoint.reply_with(7, &reply).unwrap();
            assert_eq!(
                endpoint.decode_reply(7, encoded.trim_ascii_end()),
                Ok(reply.clone())
            );
        }
    }
    for invalid in [
        r#"{"editor":{"state":"unknown"}}"#,
        r#"{"editor":{"state":"unavailable"}}"#,
        r#"{"editor":{"state":"floating","width":0,"height":480}}"#,
        r#"{"editor":{"state":"floating","width":159,"height":480}}"#,
        r#"{"editor":{"state":"floating","width":640,"height":119}}"#,
        r#"{"editor":{"state":"floating","width":4097,"height":480}}"#,
        r#"{"editor":{"state":"floating","width":640,"height":2161}}"#,
        r#"{"editor":{"state":"embedded","width":480.5,"height":320}}"#,
        r#"{"editor":{"state":"floating","width":640}}"#,
        r#"{"editor":{"state":"floating","width":640,"height":480,"handle":"0x1234"}}"#,
        r#"{"editor":{"state":"closed","width":640,"height":480}}"#,
        r#"{"editor":{"state":"unsupported","height":480}}"#,
        r#"{"editor":"closed"}"#,
        r#"{"editor":{"state":"closed"},"extra":true}"#,
        r#"{"params":[]}"#,
    ] {
        let frame = result_frame(invalid);
        assert_eq!(
            state.decode_reply(7, frame.as_bytes()),
            Err(Fault::Request),
            "{invalid}"
        );
        assert_eq!(
            state.validate_reply(7, frame.as_bytes()),
            Err(Fault::Request),
            "{invalid}"
        );
    }
    for (call, wrong_state, raw) in [
        (
            &open,
            EMBEDDED,
            r#"{"editor":{"state":"embedded","width":480,"height":320}}"#,
        ),
        (&open, Editor::Closed, r#"{"editor":{"state":"closed"}}"#),
        (
            &close,
            FLOATING,
            r#"{"editor":{"state":"floating","width":640,"height":480}}"#,
        ),
        (
            &state,
            Editor::Unavailable,
            r#"{"editor":{"state":"unavailable"}}"#,
        ),
        (
            &state,
            Editor::Embedded {
                width: 480,
                height: 0,
            },
            r#"{"editor":{"state":"embedded","width":480,"height":0}}"#,
        ),
    ] {
        let frame = result_frame(raw);
        assert_eq!(call.decode_reply(7, frame.as_bytes()), Err(Fault::Request));
        assert_eq!(
            call.reply_with(
                7,
                &Reply::Editor {
                    editor: wrong_state
                }
            ),
            Err(Fault::Internal)
        );
    }
    for call in [&list, &open, &close, &state] {
        assert_eq!(call.reply(7, ""), Err(Fault::Internal));
    }

    let error =
        br#"{"error":{"code":-32008,"message":"EDITOR_UNSUPPORTED"},"id":7,"jsonrpc":"2.0"}"#;
    for call in [&open, &close] {
        assert_eq!(call.decode_reply(7, error), Err(Fault::EditorUnsupported));
        assert_eq!(call.validate_reply(7, error), Err(Fault::EditorUnsupported));
    }
    assert!(!Fault::EditorUnsupported.fatal());
    for call in [&state, &list, &Call::Ping {}] {
        assert_eq!(call.decode_reply(7, error), Err(Fault::Request));
    }
    let old_state = Call::GetState {};
    let legacy = b"{\"id\":7,\"jsonrpc\":\"2.0\",\"result\":{\"state_b64\":\"Zg==\"}}\n";
    assert_eq!(old_state.reply(7, "Zg==").unwrap(), legacy);
    assert_eq!(old_state.validate_reply(7, legacy.trim_ascii_end()), Ok(()));
    assert_eq!(
        old_state.decode_reply(7, legacy.trim_ascii_end()),
        Ok(Reply::State {
            state_b64: "Zg==".into()
        })
    );
    let set = Call::SetParam {
        param_id: "gain_db".into(),
        value: -12.0,
    };
    let ack = b"{\"id\":7,\"jsonrpc\":\"2.0\",\"result\":{\"ok\":true}}\n";
    assert_eq!(set.reply(7, "").unwrap(), ack);
    assert_eq!(set.reply_with(7, &Reply::Ok).unwrap(), ack);
    assert_eq!(set.decode_reply(7, ack.trim_ascii_end()), Ok(Reply::Ok));
}

fn ready(mixer: &AudioMixer, source: &str, slot: &str) -> AudioPluginControls {
    until(|| {
        let controls = mixer.audio_plugin_controls(source, slot).ok()?;
        mixer
            .audio_plugin_controls_are_current(&controls)
            .then_some(controls)
    })
}

fn mixer_config(id: &str) -> AudioSourceConfig {
    source(id, vec![slot("fx", "mock.gain")])
}

fn pcm(mixer: &mut AudioMixer, source: &str) -> Vec<f32> {
    mixer.process_source(source, &INPUT).unwrap()
}

fn assert_saved(mixer: &AudioMixer, source: &str, state: &str) {
    assert_eq!(
        mixer.source(source).unwrap().config.plugin_chain[0]
            .state_b64
            .as_deref(),
        Some(state)
    );
}

#[test]
fn mixer_commits_parameter_without_replacing_editor_or_sibling() {
    let root = Temp::new();
    let mut mixer =
        AudioMixer::with_plugin_host(48_000, 2, options(&root.0, Path::new(HOST))).unwrap();
    let target = mixer_config("target");
    mixer.add_source(target.clone()).unwrap();
    mixer.add_source(mixer_config("sibling")).unwrap();
    let controls = ready(&mixer, "target", "fx");
    let sibling = ready(&mixer, "sibling", "fx");
    assert_eq!(
        sibling.open_audio_plugin_editor(Mode::Floating),
        Ok(FLOATING)
    );
    assert_eq!(
        controls.open_audio_plugin_editor(Mode::Embedded),
        Ok(EMBEDDED)
    );
    let edit = controls
        .prepare_audio_plugin_param("gain_db", -12.0)
        .unwrap();
    let snapshot = mixer.commit_audio_plugin_param(edit).unwrap();
    assert_eq!(
        snapshot,
        AudioPluginParamSnapshot {
            param: gain(-12.0),
            state_b64: GAIN_MINUS_12.into()
        }
    );
    assert_saved(&mixer, "target", GAIN_MINUS_12);
    assert_gain(&pcm(&mut mixer, "target"), -12.0);
    assert_gain(&pcm(&mut mixer, "sibling"), 0.0);
    assert_eq!(controls.get_audio_plugin_editor_state(), Ok(EMBEDDED));
    assert_eq!(sibling.get_audio_plugin_editor_state(), Ok(FLOATING));
    assert_eq!(sibling.get_audio_plugin_params(), Ok(vec![gain(0.0)]));

    let mut acknowledged = target;
    acknowledged.plugin_chain[0].state_b64 = Some(snapshot.state_b64);
    mixer.source_mut("target").unwrap().config = acknowledged;
    mixer.reconcile_plugins();
    assert!(mixer.audio_plugin_controls_are_current(&controls));
    assert_eq!(controls.get_audio_plugin_editor_state(), Ok(EMBEDDED));
    assert_gain(&pcm(&mut mixer, "target"), -12.0);
    mixer.restart_audio_plugin_host("target", "fx").unwrap();

    let restarted = ready(&mixer, "target", "fx");
    assert!(!mixer.audio_plugin_controls_are_current(&controls));
    assert_eq!(
        restarted.get_audio_plugin_editor_state(),
        Ok(Editor::Closed)
    );
    assert_eq!(restarted.get_audio_plugin_params(), Ok(vec![gain(-12.0)]));
    assert_eq!(sibling.get_audio_plugin_editor_state(), Ok(FLOATING));
    assert_eq!(sibling.get_audio_plugin_params(), Ok(vec![gain(0.0)]));
    assert_saved(&mixer, "target", GAIN_MINUS_12);
    assert_gain(&pcm(&mut mixer, "target"), -12.0);
}

#[test]
fn mixer_drops_uncommitted_edit_and_recovers_last_committed_state() {
    for expire in [false, true] {
        let root = Temp::new();
        let mut mixer =
            AudioMixer::with_plugin_host(48_000, 2, options(&root.0, Path::new(HOST))).unwrap();
        mixer.add_source(mixer_config("target")).unwrap();
        let controls = ready(&mixer, "target", "fx");
        assert_eq!(
            controls.open_audio_plugin_editor(Mode::Floating),
            Ok(FLOATING)
        );
        let initial = controls
            .prepare_audio_plugin_param("gain_db", -12.0)
            .unwrap();
        assert_eq!(
            mixer.commit_audio_plugin_param(initial).unwrap().state_b64,
            GAIN_MINUS_12
        );
        assert_gain(&pcm(&mut mixer, "target"), -12.0);
        let pending = controls.prepare_audio_plugin_param("gain_db", 6.0).unwrap();
        assert_eq!(
            controls
                .prepare_audio_plugin_param("gain_db", 0.0)
                .unwrap_err(),
            ControlError::Busy
        );
        match controls.get_audio_plugin_params() {
            Ok(params) => assert_eq!(params, vec![gain(-12.0)]),
            Err(error) => assert_eq!(error, ControlError::Busy),
        }
        let dry_or_committed = pcm(&mut mixer, "target");
        if dry_or_committed != INPUT {
            assert_gain(&dry_or_committed, -12.0);
        }
        assert_saved(&mixer, "target", GAIN_MINUS_12);

        if expire {
            until(|| (!mixer.audio_plugin_controls_are_current(&controls)).then_some(()));
            let recovered = ready(&mixer, "target", "fx");
            assert!(mixer.commit_audio_plugin_param(pending).is_err());
            assert!(mixer.audio_plugin_controls_are_current(&recovered));
        } else {
            drop(pending);
            until(|| (!mixer.audio_plugin_controls_are_current(&controls)).then_some(()));
        }
        let recovered = ready(&mixer, "target", "fx");
        assert_eq!(recovered.get_audio_plugin_params(), Ok(vec![gain(-12.0)]));
        assert_eq!(
            recovered.get_audio_plugin_editor_state(),
            Ok(Editor::Closed)
        );
        assert_saved(&mixer, "target", GAIN_MINUS_12);
        assert_gain(&pcm(&mut mixer, "target"), -12.0);
    }
}

const IDLE_PEER: &str = r####"
#![forbid(unsafe_code)]

use std::{
    fs::{self, OpenOptions},
    io::{self, BufRead, Read, Seek, SeekFrom, Write},
    path::PathBuf,
    sync::mpsc,
    thread,
    time::Duration,
};

fn field<'a>(line: &'a str, key: &str) -> &'a str {
    line.split_once(&format!("\"{key}\":")).unwrap().1.trim_start()
}

fn number(line: &str, key: &str) -> u64 {
    field(line, key).split(|c: char| !c.is_ascii_digit()).next().unwrap().parse().unwrap()
}

fn string(line: &str, key: &str) -> String {
    let mut escaped = false;
    let mut value = String::new();
    for ch in field(line, key).strip_prefix('"').unwrap().chars() {
        if escaped {
            assert!(matches!(ch, '"' | '\\' | '/'));
            value.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return value;
        } else {
            value.push(ch);
        }
    }
    panic!("unterminated fixture input");
}

fn main() {
    assert_eq!(std::env::args().nth(1).as_deref(), Some("--stdio"));
    let exe = std::env::current_exe().unwrap();
    let home = exe.parent().unwrap();
    let legacy = home.join("legacy").exists();
    let mut ring = None;
    let mut editor = r#"{"state":"closed"}"#;
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            if tx.send(line.unwrap()).is_err() {
                return;
            }
        }
    });
    loop {
        if home.join("exit").exists() && editor.contains("floating") {
            fs::write(home.join("exited"), b"").unwrap();
            return;
        }
        let line = match rx.recv_timeout(Duration::from_millis(3)) {
            Ok(line) => line,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        };
        let id = number(&line, "id");
        let method = string(&line, "method");
        if legacy && matches!(method.as_str(), "GetEditorState" | "ListParams" | "OpenEditor" | "CloseEditor") {
            println!(r#"{{"jsonrpc":"2.0","id":{id},"error":{{"code":-32601,"message":"METHOD_NOT_FOUND"}}}}"#);
            io::stdout().flush().unwrap();
            continue;
        }
        let result = match method.as_str() {
            "Hello" => r#"{"protocol_version":1}"#.into(),
            "LoadPlugin" => {
                let path = PathBuf::from(string(&line, "shm_path"));
                ring = Some(OpenOptions::new().read(true).write(true).open(path).unwrap());
                r#"{"ok":true}"#.into()
            }
            "SetState" | "UnloadPlugin" | "Ping" | "Shutdown" => r#"{"ok":true}"#.into(),
            "OpenEditor" => {
                assert_eq!(string(&line, "mode"), "floating");
                editor = r#"{"state":"floating","width":640,"height":480}"#;
                format!(r#"{{"editor":{editor}}}"#)
            }
            "GetEditorState" => format!(r#"{{"editor":{editor}}}"#),
            "ProcessBlock" => {
                let seq = number(&line, "seq");
                let frames = number(&line, "frames");
                let ring = ring.as_mut().unwrap();
                let mut header = [0; 48];
                ring.seek(SeekFrom::Start(0)).unwrap();
                ring.read_exact(&mut header).unwrap();
                let channels = u16::from_le_bytes(header[12..14].try_into().unwrap());
                let input = u64::from_le_bytes(header[32..40].try_into().unwrap());
                let output = u64::from_le_bytes(header[40..48].try_into().unwrap());
                let mut pcm = vec![0; frames as usize * usize::from(channels) * 4];
                ring.seek(SeekFrom::Start(input)).unwrap();
                ring.read_exact(&mut pcm).unwrap();
                for word in pcm.chunks_exact_mut(4) {
                    let sample = f32::from_le_bytes((&*word).try_into().unwrap());
                    word.copy_from_slice(&(sample * 0.5).to_le_bytes());
                }
                ring.seek(SeekFrom::Start(output)).unwrap();
                ring.write_all(&pcm).unwrap();
                header[20..24].copy_from_slice(&2_u32.to_le_bytes());
                ring.seek(SeekFrom::Start(0)).unwrap();
                ring.write_all(&header).unwrap();
                ring.flush().unwrap();
                format!(r#"{{"seq":{seq},"frames":{frames}}}"#)
            }
            _ => panic!("unexpected fixture method {method}"),
        };
        println!(r#"{{"jsonrpc":"2.0","id":{id},"result":{result}}}"#);
        io::stdout().flush().unwrap();
        if method == "Shutdown" {
            return;
        }
    }
}
"####;

fn compile_idle_peer(root: &Path) -> PathBuf {
    let source = root.join("idle_peer.rs");
    let executable = root.join(format!("idle_peer{}", std::env::consts::EXE_SUFFIX));
    fs::write(&source, IDLE_PEER).unwrap();
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let status = Command::new(rustc)
        .arg("--edition=2021")
        .arg(source)
        .arg("-o")
        .arg(&executable)
        .status()
        .unwrap();
    assert!(status.success(), "could not build idle peer");
    executable
}

#[test]
fn mixer_clears_editor_after_idle_peer_exit_and_recovers_dry() {
    let root = Temp::new();
    let binary = compile_idle_peer(&root.0);
    let mut opts = options(&root.0, &binary);
    opts.initial_backoff = Duration::from_secs(2);
    opts.max_backoff = opts.initial_backoff;
    let mut mixer = AudioMixer::with_plugin_host(48_000, 2, opts).unwrap();
    mixer.add_source(mixer_config("target")).unwrap();
    let old = ready(&mixer, "target", "fx");
    assert_eq!(old.open_audio_plugin_editor(Mode::Floating), Ok(FLOATING));
    let wet = INPUT.map(|sample| sample * 0.5);
    assert_eq!(pcm(&mut mixer, "target"), wet);
    fs::write(root.0.join("exit"), b"").unwrap();
    until(|| root.0.join("exited").exists().then_some(()));
    // Observe retirement without sending audio or editor RPCs to the dead generation.
    until(|| (!mixer.audio_plugin_controls_are_current(&old)).then_some(()));
    let recovering = mixer.audio_plugin_controls("target", "fx").unwrap();
    assert_eq!(
        recovering.get_audio_plugin_editor_state(),
        Ok(Editor::Unavailable)
    );
    assert_eq!(pcm(&mut mixer, "target"), INPUT);
    let recovered = ready(&mixer, "target", "fx");
    assert_eq!(
        recovered.get_audio_plugin_editor_state(),
        Ok(Editor::Closed)
    );
    assert_eq!(
        old.open_audio_plugin_editor(Mode::Floating),
        Err(ControlError::Unavailable)
    );
    assert_eq!(
        recovered.get_audio_plugin_editor_state(),
        Ok(Editor::Closed)
    );
    assert_eq!(pcm(&mut mixer, "target"), wet);
    assert_eq!(
        mixer.audio_plugin_status().slots[0].state,
        AudioPluginSlotState::Active
    );
    drop(mixer);

    fs::write(root.0.join("legacy"), b"").unwrap();
    let mut legacy = AudioMixer::with_plugin_host(48_000, 2, options(&root.0, &binary)).unwrap();
    legacy.add_source(mixer_config("legacy")).unwrap();
    let controls = ready(&legacy, "legacy", "fx");
    assert_eq!(
        controls.get_audio_plugin_editor_state(),
        Ok(Editor::Unavailable)
    );
    assert_eq!(
        controls.get_audio_plugin_params(),
        Err(ControlError::Unavailable)
    );
    assert_eq!(
        controls.open_audio_plugin_editor(Mode::Floating),
        Err(ControlError::Unavailable)
    );
    assert_eq!(
        controls.close_audio_plugin_editor(),
        Err(ControlError::Unavailable)
    );
    assert!(legacy.audio_plugin_controls_are_current(&controls));
    assert_eq!(pcm(&mut legacy, "legacy"), wet);
    assert_eq!(
        legacy.audio_plugin_status().slots[0].state,
        AudioPluginSlotState::Active
    );
}
