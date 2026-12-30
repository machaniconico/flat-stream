use flat_audio::{
    AudioBus, AudioMixer, AudioPluginFailure as Failure, AudioPluginHostOptions,
    AudioPluginRecovery as Recovery, AudioPluginSlotState as State, AudioPluginSlotStatus,
};
use flat_core::{
    audio_plugin_protocol::{
        MAX_RPC_LINE_BYTES, MAX_STATE_B64_BYTES, PROTOCOL_VERSION, SHM_HEADER_BYTES,
    },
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
const REQUEST: (i32, &str) = (-32600, "INVALID_REQUEST");
const PARAMS: (i32, &str) = (-32602, "INVALID_PARAMS");
const NOT_LOADED: (i32, &str) = (-32004, "PLUGIN_NOT_LOADED");
const RING: (i32, &str) = (-32005, "RING_INVALID");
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
                "flat-vst-s7-{}-{}",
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

fn assert_bits(actual: &[f32], expected: &[f32]) {
    assert_eq!(actual.len(), expected.len());
    for (index, (&actual, &expected)) in actual.iter().zip(expected).enumerate() {
        assert_eq!(actual.to_bits(), expected.to_bits(), "PCM sample {index}");
    }
}

#[test]
fn rpc_v1_handshake_and_lifecycle() {
    assert_eq!(PROTOCOL_VERSION, 1);
    let dir = Temp::new();
    let ring = dir.0.join("first");
    let next_ring = dir.0.join("second");
    STEREO.create(&ring);
    STEREO.create(&next_ring);
    let mut rpc = Rpc::spawn();
    rpc.hello();
    rpc.ok("Ping", "{}", OK);
    rpc.rejection("ping", "{}", (-32601, "METHOD_NOT_FOUND"));
    for (method, params) in [
        ("UnloadPlugin", "{}"),
        ("GetState", "{}"),
        ("SetState", r#"{"state_b64":""}"#),
        ("SetParam", r#"{"param_id":"gain_db","value":3}"#),
    ] {
        rpc.rejection(method, params, NOT_LOADED);
    }
    rpc.rejection("ProcessBlock", &block(1, 1), NOT_LOADED);
    let load = STEREO.load(&ring, "mock.stateful", "vst3");
    rpc.ok("LoadPlugin", &load, OK);
    rpc.ok("SetState", r#"{"state_b64":"Zg=="}"#, OK);
    rpc.rejection("LoadPlugin", &load, (-32003, "ALREADY_LOADED"));
    rpc.ok("GetState", "{}", r#"{"state_b64":"Zg=="}"#);
    assert_bits(
        &STEREO.exchange(&mut rpc, &ring, 1, &[0.25, -0.5]),
        &[0.25, -0.5],
    );
    rpc.ok("UnloadPlugin", "{}", OK);
    rpc.ok(
        "LoadPlugin",
        &STEREO.load(&next_ring, "mock.stateful", "vst2"),
        OK,
    );
    rpc.ok("GetState", "{}", r#"{"state_b64":""}"#);
    assert_bits(
        &STEREO.exchange(&mut rpc, &next_ring, 1, &[-0.25, 0.125]),
        &[-0.25, 0.125],
    );
    rpc.shutdown();

    let mut before_hello = Rpc::spawn();
    before_hello.rejection("Ping", "{}", REQUEST);
    before_hello.exit(false);
    let mut incompatible = Rpc::spawn();
    incompatible.rejection(
        "Hello",
        r#"{"protocol_version":2}"#,
        (-32001, "VERSION_MISMATCH"),
    );
    incompatible.exit(false);
    let mut repeated = Rpc::spawn();
    repeated.hello();
    repeated.rejection("Hello", r#"{"protocol_version":1}"#, REQUEST);
    repeated.exit(false);
}

#[test]
fn rpc_bounds_ids_and_state_are_strict() {
    assert_eq!(MAX_RPC_LINE_BYTES, 270_336);
    assert_eq!(MAX_STATE_B64_BYTES, 262_144);
    let mut rpc = Rpc::spawn();
    let mut hello = Rpc::frame(1, "Hello", r#"{"protocol_version":1}"#).into_bytes();
    hello.resize(MAX_RPC_LINE_BYTES, b' ');
    hello.extend_from_slice(b"\r\n");
    rpc.send(&hello);
    rpc.reply(Some(1), r#""result""#, r#"{"protocol_version":1}"#);
    rpc.next = 2;
    rpc.ok("Ping", "{}", OK);
    rpc.shutdown();

    let mut oversize = Rpc::frame(2, "Ping", "{}").into_bytes();
    oversize.resize(MAX_RPC_LINE_BYTES + 1, b' ');
    oversize.push(b'\n');
    for bytes in [&oversize[..], b"\xff\n", b"\n", b"{}\r{}\n"] {
        let mut child = Rpc::spawn();
        child.hello();
        child.send(bytes);
        // Oversize may retain an already usable ID. A parse failure has no ID.
        let reply = child.replies.recv_timeout(WAIT).unwrap();
        let fields = object(std::str::from_utf8(&reply).unwrap());
        assert_eq!(fields.len(), 3);
        assert_eq!(fields[r#""jsonrpc""#], r#""2.0""#);
        let id = fields[r#""id""#];
        assert!(id == "null" || (bytes == oversize && id == "2"), "{id}");
        assert_eq!(
            object(fields[r#""error""#]),
            object(r#"{"code":-32700,"message":"PARSE_ERROR"}"#)
        );
        child.exit(false);
    }

    let mut partial = Rpc::spawn();
    partial.hello();
    partial.send(Rpc::frame(2, "Ping", "{}").as_bytes());
    drop(partial.stdin.take());
    partial.error(None, PARSE);
    partial.exit(false);

    for (frame, id) in [
        (format!("[{}]", Rpc::frame(2, "Ping", "{}")), None),
        (Rpc::frame(2, "Ping", r#"{"key":{"x":1,"x":2}}"#), Some(2)),
        (Rpc::frame(4, "Ping", "{}"), Some(4)),
        (
            Rpc::frame(2, "Ping", "{}").replace("\"id\":2", "\"id\":2e0"),
            None,
        ),
    ] {
        let mut child = Rpc::spawn();
        child.hello();
        child.send(format!("{frame}\n").as_bytes());
        child.error(id, REQUEST);
        child.exit(false);
    }

    let dir = Temp::new();
    let ring = dir.0.join("ring");
    STEREO.create(&ring);
    let mut child = Rpc::spawn();
    child.hello();
    child.ok(
        "LoadPlugin",
        &STEREO.load(&ring, "mock.stateful", "clap"),
        OK,
    );
    let max = "YWJj".repeat(MAX_STATE_B64_BYTES / 4);
    let max = format!(r#"{{"state_b64":"{max}"}}"#);
    child.ok("SetState", &max, OK);
    child.ok("GetState", "{}", &max);
    let over = max.replacen("\"}", "A\"}", 1);
    child.rejection("SetState", &over, PARAMS);
    for invalid in ["Zh==", "Zg", "Z=g=", "Zg==AAAA", "_w==", "Z g=", "Zg==\\n"] {
        child.rejection(
            "SetState",
            &format!(r#"{{"state_b64":"{invalid}"}}"#),
            PARAMS,
        );
    }
    child.ok("GetState", "{}", &max);
    child.ok("SetState", r#"{"state_b64":""}"#, OK);
    child.ok("GetState", "{}", r#"{"state_b64":""}"#);
    child.ok("UnloadPlugin", "{}", OK);
    STEREO.create(&ring);
    child.ok("LoadPlugin", &STEREO.load(&ring, "mock.gain", "vst3"), OK);
    child.ok("SetParam", r#"{"param_id":"gain_db","value":6}"#, OK);
    let input = [0.125, -0.25];
    let gain = 10_f32.powf(6.0 / 20.0);
    let mut seq = 1;
    let nested = |count| {
        format!(
            r#"{{"param_id":"gain_db","value":{}0{}}}"#,
            "[".repeat(count),
            "]".repeat(count)
        )
    };
    for invalid in [
        r#"{"param_id":"unknown","value":0}"#.to_owned(),
        r#"{"param_id":"gain_db","value":"6"}"#.to_owned(),
        r#"{"param_id":"gain_db","value":-97.0}"#.to_owned(),
        r#"{"param_id":"gain_db","value":25.0}"#.to_owned(),
        nested(14),
    ] {
        child.rejection("SetParam", &invalid, PARAMS);
        for (wet, dry) in STEREO
            .exchange(&mut child, &ring, seq, &input)
            .into_iter()
            .zip(input)
        {
            assert!((wet - dry * gain).abs() <= 1e-6);
        }
        seq += 1;
    }
    child.rejection("SetParam", &nested(15), REQUEST);
    child.exit(false);

    STEREO.create(&ring);
    let mut overflow = Rpc::spawn();
    overflow.hello();
    overflow.ok("LoadPlugin", &STEREO.load(&ring, "mock.gain", "vst3"), OK);
    let id = overflow.request("SetParam", r#"{"param_id":"gain_db","value":1e400}"#);
    assert_eq!(id, 3);
    overflow.error(None, PARSE);
    overflow.exit(false);
}

#[test]
fn ring_v1_layout_wrap_and_interleaved_processing() {
    assert_eq!(SHM_HEADER_BYTES, 48);
    assert_eq!(STEREO.bank(), 3840);
    assert_eq!(STEREO.offsets(0), (48, 7728));
    assert_eq!(STEREO.offsets(1), (3888, 11568));
    let upper = Geometry {
        rate: 192_000,
        channels: 8,
        frames: 8192,
    };
    let mono = Geometry {
        rate: 8000,
        channels: 1,
        frames: 7,
    };
    let dir = Temp::new();
    for (geometry, size) in [(STEREO, 15_408), (mono, 160), (upper, 1_048_624)] {
        let path = dir.0.join("bank");
        let mut bytes = geometry.create(&path);
        assert_eq!(bytes.len(), size);
        assert_eq!(&bytes[..48], &geometry.header(0, 0));
        bytes[48..].fill(0x55);
        fs::write(&path, bytes).unwrap();
        let mut rpc = Rpc::spawn();
        rpc.hello();
        rpc.ok(
            "LoadPlugin",
            &geometry.load(&path, "mock.invert", "vst2"),
            OK,
        );
        for seq in 1..=5 {
            let frames = if seq < 5 { geometry.frames } else { 1 };
            let input: Vec<_> = (0..frames * u32::from(geometry.channels))
                .map(|sample| {
                    if sample == 0 {
                        -0.0
                    } else {
                        ((sample % 31) as f32 - seq as f32) / 64.0
                    }
                })
                .collect();
            let expected: Vec<_> = input.iter().map(|sample| -sample).collect();
            let output = geometry.exchange(&mut rpc, &path, seq, &input);
            assert_bits(&output, &expected);
        }
        rpc.ok("UnloadPlugin", "{}", OK);
        geometry.create(&path);
        rpc.ok("LoadPlugin", &geometry.load(&path, "mock.gain", "clap"), OK);
        let input: Vec<_> = (0..geometry.channels)
            .map(|channel| {
                if channel == 0 {
                    -0.0
                } else {
                    f32::from(channel) / 32.0
                }
            })
            .collect();
        assert_bits(&geometry.exchange(&mut rpc, &path, 1, &input), &input);
        rpc.ok("SetParam", r#"{"param_id":"gain_db","value":-12}"#, OK);
        for (wet, dry) in geometry
            .exchange(&mut rpc, &path, 2, &input)
            .into_iter()
            .zip(input)
        {
            assert!((wet - dry * 10_f32.powf(-12.0 / 20.0)).abs() <= 1e-6);
        }
        rpc.shutdown();
    }
}

#[test]
fn ring_rejects_invalid_layout_and_nonfinite_input() {
    let dir = Temp::new();
    let path = dir.0.join("ring");
    let missing = dir.0.join("missing");
    let initial = STEREO.create(&path);
    let mut unloaded = Rpc::spawn();
    unloaded.hello();
    for candidate in [&path, &missing] {
        unloaded.rejection(
            "LoadPlugin",
            &STEREO.load(candidate, "mock.foreign", "clap"),
            (-32002, "PLUGIN_UNAVAILABLE"),
        );
        unloaded.rejection("GetState", "{}", NOT_LOADED);
        unloaded.ok("Ping", "{}", OK);
    }
    unloaded.shutdown();
    assert_eq!(fs::read(&path).unwrap(), initial);
    assert!(!missing.exists());
    let load_bad = |candidate: &Path| {
        let mut rpc = Rpc::spawn();
        rpc.hello();
        rpc.rejection(
            "LoadPlugin",
            &STEREO.load(candidate, "mock.gain", "vst3"),
            RING,
        );
        rpc.exit(false);
    };
    load_bad(&missing);
    load_bad(&dir.0);
    #[cfg(unix)]
    {
        let symlink = dir.0.join("symlink");
        std::os::unix::fs::symlink(&path, &symlink).unwrap();
        load_bad(&symlink);
        assert_eq!(fs::read(&path).unwrap(), initial);
    }
    let load = STEREO.load(&path, "mock.gain", "vst3");
    for length in [initial.len() - 1, initial.len() + 1] {
        let mut invalid = initial.clone();
        invalid.resize(length, 0);
        fs::write(&path, &invalid).unwrap();
        load_bad(&path);
        assert_eq!(fs::read(&path).unwrap(), invalid);
    }
    for offset in [0, 4, 6, 8, 12, 14, 16, 20, 24, 32, 40] {
        let mut invalid = initial.clone();
        invalid[offset] ^= 0x80;
        fs::write(&path, &invalid).unwrap();
        load_bad(&path);
        assert_eq!(fs::read(&path).unwrap(), invalid);
    }

    STEREO.create(&path);
    let mut rpc = Rpc::spawn();
    rpc.hello();
    rpc.ok("LoadPlugin", &load, OK);
    for (seq, frames) in [(1, 0), (1, 481), (0, 1), (9_007_199_254_740_992, 1)] {
        rpc.rejection("ProcessBlock", &block(seq, frames), PARAMS);
        assert_eq!(fs::read(&path).unwrap(), initial);
    }
    assert_bits(
        &STEREO.exchange(&mut rpc, &path, 1, &[0.25, 0.5]),
        &[0.25, 0.5],
    );
    rpc.shutdown();

    let reject_block = |prepare: &dyn Fn(&mut Vec<u8>), seq, error| {
        let mut bytes = STEREO.create(&path);
        let mut rpc = Rpc::spawn();
        rpc.hello();
        rpc.ok("LoadPlugin", &load, OK);
        STEREO.publish(&mut bytes, 1, &[0.125, 0.25]);
        prepare(&mut bytes);
        fs::write(&path, &bytes).unwrap();
        rpc.rejection("ProcessBlock", &block(seq, 1), error);
        rpc.exit(false);
        assert_eq!(
            fs::read(&path).unwrap(),
            bytes,
            "failed block wrote to ring"
        );
    };
    for offset in [0, 4, 6, 8, 12, 14, 16, 20, 24, 32, 40] {
        reject_block(&|bytes| bytes[offset] ^= 0x80, 1, RING);
    }
    reject_block(
        &|bytes| {
            bytes.pop();
        },
        1,
        RING,
    );
    reject_block(&|bytes| bytes.push(0), 1, RING);
    reject_block(&|bytes| STEREO.publish(bytes, 2, &[0.125, 0.25]), 2, RING);
    for sample in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        reject_block(
            &|bytes| STEREO.publish(bytes, 1, &[0.25, sample]),
            1,
            (-32006, "NON_FINITE_INPUT"),
        );
    }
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

fn row(mixer: &AudioMixer, source: &str, slot: &str) -> AudioPluginSlotStatus {
    mixer
        .audio_plugin_status()
        .slots
        .into_iter()
        .find(|row| row.source_id == source && row.slot_id == slot)
        .expect("expected configured slot")
}

fn approach(
    mixer: &mut AudioMixer,
    source: &str,
    slot: &str,
    input: &[f32],
    state: State,
) -> Vec<f32> {
    until(|| {
        let output = mixer.process_source(source, input).unwrap();
        (row(mixer, source, slot).state == state).then_some(output)
    })
}

#[test]
fn timeout_crash_and_poison_return_the_entire_current_dry_block() {
    for (plugin, state, failure) in [
        ("mock.delay_hang", State::BypassedTimeout, Failure::Timeout),
        ("mock.crash", State::BypassedCrashed, Failure::Crashed),
        (
            "mock.nan_poison",
            State::BypassedCrashed,
            Failure::NonFiniteOutput,
        ),
    ] {
        let dir = Temp::new();
        let mut opts = options(&dir.0, Path::new(HOST));
        opts.initial_backoff = Duration::from_secs(1);
        opts.max_backoff = opts.initial_backoff;
        let mut mixer = AudioMixer::with_plugin_host(48_000, 2, opts).unwrap();
        let mut fault = slot("fault", plugin);
        fault.bypass_on_error = false;
        mixer.add_source(source("faulty", vec![fault])).unwrap();
        mixer
            .add_source(source("healthy", vec![slot("invert", "mock.invert")]))
            .unwrap();
        let first = [0.125, -0.0, -0.25, 0.375];
        assert_bits(
            &approach(&mut mixer, "healthy", "invert", &first, State::Active),
            &[-0.125, 0.0, 0.25, -0.375],
        );
        let start = Instant::now();
        until(|| {
            let tick = Instant::now();
            let output = mixer.process_source("faulty", &first).unwrap();
            assert_bits(&output, &first);
            assert!(tick.elapsed() < Duration::from_millis(500), "{plugin}");
            (row(&mixer, "faulty", "fault").state == state).then_some(())
        });
        assert!(start.elapsed() < WAIT);
        let fault = row(&mixer, "faulty", "fault");
        assert_eq!(fault.failure, Some(failure));
        assert_eq!(fault.recovery, Recovery::Scheduled);
        assert!(fault.can_restart);
        let second = [0.0, -0.0, 0.0625, -0.5, 0.25, -0.125];
        assert_bits(&mixer.process_source("faulty", &second).unwrap(), &second);
        assert_bits(
            &mixer.process_source("healthy", &second).unwrap(),
            &[-0.0, 0.0, -0.0625, 0.5, -0.25, 0.125],
        );
        assert_eq!(row(&mixer, "healthy", "invert").state, State::Active);
        assert!(mixer.audio_plugin_status().available);
    }
}

// This fixture uses only std. It holds the same file across requests and logs the
// generation path and accepted control/audio requests for assertions by the test.
const PEER: &str = r####"
use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufRead, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

fn value<'a>(line: &'a str, field: &str) -> &'a str {
    let suffix = line.split_once(&format!("\"{field}\"")).unwrap().1;
    suffix.trim_start().strip_prefix(':').unwrap().trim_start()
}

fn number(line: &str, field: &str) -> u64 {
    let digits = value(line, field);
    digits[..digits.find(|c: char| !c.is_ascii_digit()).unwrap_or(digits.len())].parse().unwrap()
}

fn string<'a>(line: &'a str, field: &str) -> &'a str {
    let text = value(line, field).strip_prefix('"').unwrap();
    let mut escaped = false;
    for (offset, byte) in text.bytes().enumerate() {
        if escaped {
            escaped = false;
        } else if byte == b'\\' {
            escaped = true;
        } else if byte == b'"' {
            return &text[..offset];
        }
    }
    panic!("unterminated string");
}

fn note(log: &Path, line: &str) {
    OpenOptions::new().create(true).append(true).open(log).unwrap()
        .write_all(format!("{line}\n").as_bytes()).unwrap();
}

fn reply(id: u64, result: &str) {
    println!(r#"{{"jsonrpc":"2.0","id":{id},"result":{result}}}"#);
    io::stdout().flush().unwrap();
}

fn pause() {
    // Long enough for the parent to time out and retire, finite if the test fails.
    thread::sleep(Duration::from_secs(2));
}

fn main() {
    assert_eq!(std::env::args().nth(1).as_deref(), Some("--stdio"));
    let exe = std::env::current_exe().unwrap();
    let home = exe.parent().unwrap();
    let mode = fs::read_to_string(home.join("mode")).unwrap();
    let log = home.join("events");
    let stdin = io::stdin();
    let mut ring = None;
    let mut plugin = String::new();
    let mut channels = 0;
    let mut generation = 0;
    for line in stdin.lock().lines() {
        let line = line.unwrap();
        let id = number(&line, "id");
        match string(&line, "method") {
            "Hello" => {
                reply(id, r#"{"protocol_version":1}"#);
                if mode == "no-read" {
                    pause();
                    return;
                }
            }
            "LoadPlugin" => {
                plugin = string(&line, "plugin_id").to_owned();
                let path = PathBuf::from(string(&line, "shm_path").replace("\\\\", "\\").replace("\\\"", "\""));
                let previous = fs::read_to_string(&log).unwrap_or_default();
                let prior_rings: Vec<_> = previous.lines().filter_map(|line| line.strip_prefix("ring ")).collect();
                generation = prior_rings.len() + 1;
                if mode == "late" && generation > 1 {
                    note(&log, if Path::new(prior_rings[0]).exists() { "old ring present" } else { "old ring removed" });
                }
                note(&log, &format!("ring {}", path.display()));
                channels = number(&line, "channels") as usize;
                ring = Some(OpenOptions::new().read(true).write(true).open(path).unwrap());
                reply(id, r#"{"ok":true}"#);
                if mode == "blocked-restore" {
                    note(&log, "reader parked after load");
                    pause();
                    return;
                }
            }
            "SetState" => {
                note(&log, &format!("state {generation} {}", string(&line, "state_b64")));
                reply(id, r#"{"ok":true}"#);
            }
            "ProcessBlock" => {
                let seq = number(&line, "seq");
                let frames = number(&line, "frames");
                note(&log, &format!("process {generation} {plugin} {seq} {frames}"));
                if mode == "eof" || (mode == "recover" && generation == 1) {
                    return;
                }
                if mode == "bad-json" {
                    println!("{{");
                    return;
                }
                if mode == "over-cap" {
                    println!("{}", " ".repeat(270_337));
                    return;
                }
                if mode == "late" && generation == 1 {
                    thread::sleep(Duration::from_millis(170));
                }
                if mode == "budget" {
                    let delay = match (plugin.as_str(), frames) {
                        ("mock.invert", 8192) => 140,
                        ("mock.gain", 3) => 155,
                        _ => 0,
                    };
                    thread::sleep(Duration::from_millis(delay));
                }
                publish(ring.as_mut().unwrap(), frames as usize * channels, &mode, &plugin);
                let reply_id = if mode == "id" { id + 1 } else { id };
                let reply_seq = if mode == "seq" { seq + 1 } else { seq };
                let reply_frames = if mode == "frames" { frames + 1 } else { frames };
                reply(reply_id, &format!(r#"{{"seq":{reply_seq},"frames":{reply_frames}}}"#));
            }
            "Ping" | "SetParam" | "UnloadPlugin" => reply(id, r#"{"ok":true}"#),
            "Shutdown" => {
                reply(id, r#"{"ok":true}"#);
                break;
            }
            method => panic!("unexpected request {method}"),
        }
    }
}

fn publish(ring: &mut File, samples: usize, mode: &str, plugin: &str) {
    let mut header = [0; 48];
    ring.seek(SeekFrom::Start(0)).unwrap();
    ring.read_exact(&mut header).unwrap();
    let input = u64::from_le_bytes(header[32..40].try_into().unwrap());
    let output = u64::from_le_bytes(header[40..48].try_into().unwrap());
    let mut pcm = vec![0; samples * 4];
    ring.seek(SeekFrom::Start(input)).unwrap();
    ring.read_exact(&mut pcm).unwrap();
    for sample in pcm.chunks_exact_mut(4) {
        let value = f32::from_le_bytes((&*sample).try_into().unwrap());
        let value = if plugin == "mock.invert" { -value } else { value * 0.5 };
        sample.copy_from_slice(&value.to_le_bytes());
    }
    ring.seek(SeekFrom::Start(output)).unwrap();
    if mode == "sentinel" {
        ring.write_all(&pcm[..pcm.len() - 4]).unwrap();
    } else {
        ring.write_all(&pcm).unwrap();
    }
    if mode != "header" {
        header[20..24].copy_from_slice(&2_u32.to_le_bytes());
        ring.seek(SeekFrom::Start(0)).unwrap();
        ring.write_all(&header).unwrap();
    }
    ring.flush().unwrap();
}
"####;

fn compile_peer(root: &Path) -> PathBuf {
    let src = root.join("peer.rs");
    let exe = root.join(format!("peer{}", std::env::consts::EXE_SUFFIX));
    fs::write(&src, PEER).unwrap();
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let status = Command::new(rustc)
        .arg("--edition=2021")
        .arg(src)
        .arg("-o")
        .arg(&exe)
        .status()
        .unwrap();
    assert!(status.success());
    exe
}

struct Peer {
    dir: PathBuf,
    exe: PathBuf,
    rings: PathBuf,
}

impl Peer {
    fn new(root: &Path, compiled: &Path, mode: &str) -> Self {
        let dir = root.join(mode);
        let rings = dir.join("rings");
        fs::create_dir(&dir).unwrap();
        fs::create_dir(&rings).unwrap();
        let exe = dir.join(compiled.file_name().unwrap());
        fs::copy(compiled, &exe).unwrap();
        fs::write(dir.join("mode"), mode).unwrap();
        Self { dir, exe, rings }
    }

    fn options(&self) -> AudioPluginHostOptions {
        options(&self.rings, &self.exe)
    }

    fn events(&self) -> Vec<String> {
        fs::read_to_string(self.dir.join("events"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn processes(&self) -> Vec<String> {
        self.events()
            .into_iter()
            .filter(|event| event.starts_with("process "))
            .collect()
    }

    fn generations(&self) -> Vec<PathBuf> {
        self.events()
            .iter()
            .filter_map(|event| event.strip_prefix("ring ").map(PathBuf::from))
            .collect()
    }

    fn assert_clean(&self) {
        until(|| (fs::read_dir(&self.rings).unwrap().next().is_none()).then_some(()));
        assert!(self.generations().iter().all(|path| !path.exists()));
    }
}

#[test]
fn malformed_or_late_reply_cannot_commit_or_retire_a_replacement() {
    let root = Temp::new();
    let compiled = compile_peer(&root.0);
    for (mode, failure) in [
        ("bad-json", Failure::Protocol),
        ("over-cap", Failure::Protocol),
        ("id", Failure::Protocol),
        ("seq", Failure::Protocol),
        ("frames", Failure::Protocol),
        ("header", Failure::Ring),
        ("sentinel", Failure::NonFiniteOutput),
        ("eof", Failure::Crashed),
    ] {
        let peer = Peer::new(&root.0, &compiled, mode);
        let mut opts = peer.options();
        opts.initial_backoff = Duration::from_secs(2);
        opts.max_backoff = opts.initial_backoff;
        let mut mixer = AudioMixer::with_plugin_host(48_000, 2, opts).unwrap();
        mixer
            .add_source(source("source", vec![slot("fx", "mock.gain")]))
            .unwrap();
        let dry = [0.125, -0.0, -0.375, 0.25];
        until(|| {
            let output = mixer.process_source("source", &dry).unwrap();
            assert_bits(&output, &dry);
            let status = row(&mixer, "source", "fx");
            if status.state == State::BypassedCrashed {
                assert_eq!(status.failure, Some(failure.clone()), "{mode}");
                Some(())
            } else {
                assert_ne!(status.state, State::BypassedTimeout, "{mode}");
                None
            }
        });
        assert_eq!(peer.processes(), ["process 1 mock.gain 1 2"]);
        drop(mixer);
        peer.assert_clean();
    }
    let peer = Peer::new(&root.0, &compiled, "late");
    let mut opts = peer.options();
    opts.initial_backoff = Duration::from_secs(2);
    opts.max_backoff = opts.initial_backoff;
    let mut mixer = AudioMixer::with_plugin_host(48_000, 2, opts).unwrap();
    mixer
        .add_source(source("source", vec![slot("fx", "mock.gain")]))
        .unwrap();
    let old = [0.25, -0.0, -0.375, 0.125];
    assert_bits(
        &approach(&mut mixer, "source", "fx", &old, State::BypassedTimeout),
        &old,
    );
    assert_eq!(peer.processes(), ["process 1 mock.gain 1 2"]);
    let start = Instant::now();
    let queued = mixer.restart_audio_plugin_host("source", "fx").unwrap();
    assert!(start.elapsed() < Duration::from_millis(500));
    assert_eq!(queued.slots[0].state, State::BypassedTimeout);
    assert_eq!(queued.slots[0].recovery, Recovery::Starting);
    assert!(!queued.slots[0].can_restart);
    assert_eq!(
        mixer.restart_audio_plugin_host("source", "fx").unwrap(),
        queued
    );
    let fresh = [-0.125, 0.25];
    assert_bits(
        &approach(&mut mixer, "source", "fx", &fresh, State::Active),
        &[-0.0625, 0.125],
    );
    assert_bits(
        &mixer.process_source("source", &old).unwrap(),
        &[0.125, -0.0, -0.1875, 0.0625],
    );
    let paths = peer.generations();
    assert_eq!(paths.len(), 2);
    assert_ne!(paths[0], paths[1]);
    assert!(peer
        .events()
        .iter()
        .any(|event| event == "old ring removed"));
    let bytes = fs::read(&paths[1]).unwrap();
    assert_eq!(bytes[20..24], 2_u32.to_le_bytes());
    assert_eq!(bytes[24..32], 2_u64.to_le_bytes());
    assert_eq!(
        peer.processes(),
        [
            "process 1 mock.gain 1 2",
            "process 2 mock.gain 1 1",
            "process 2 mock.gain 2 2",
        ]
    );
    assert_eq!(row(&mixer, "source", "fx").failure, None);
    drop(mixer);
    peer.assert_clean();

    for mode in ["no-read", "blocked-restore"] {
        let peer = Peer::new(&root.0, &compiled, mode);
        let mut opts = peer.options();
        opts.initial_backoff = Duration::from_secs(2);
        opts.max_backoff = opts.initial_backoff;
        let mut mixer = AudioMixer::with_plugin_host(48_000, 2, opts).unwrap();
        let mut stateful = slot("fx", "mock.stateful");
        stateful.state_b64 = Some("A".repeat(MAX_STATE_B64_BYTES));
        mixer.add_source(source("source", vec![stateful])).unwrap();
        let dry = [0.125, -0.25];
        assert_bits(
            &approach(&mut mixer, "source", "fx", &dry, State::BypassedTimeout),
            &dry,
        );
        assert_eq!(row(&mixer, "source", "fx").failure, Some(Failure::Timeout));
        assert!(peer.processes().is_empty());
        if mode == "blocked-restore" {
            assert!(peer
                .events()
                .iter()
                .any(|event| event == "reader parked after load"));
        }
        drop(mixer);
        peer.assert_clean();
    }
}

#[test]
fn auto_restart_budget_cooldown_and_manual_restart_are_bounded() {
    let root = Temp::new();
    let defaults = AudioPluginHostOptions::default();
    assert_eq!(defaults.block_timeout, Duration::from_millis(10));
    assert_eq!(defaults.max_auto_restarts, 3);
    assert_eq!(defaults.initial_backoff, Duration::from_millis(100));
    assert_eq!(defaults.max_backoff, Duration::from_millis(400));
    assert_eq!(defaults.cooldown, Duration::from_secs(30));

    for (field, bad) in [
        ("block", Duration::ZERO),
        ("block", Duration::from_millis(251)),
        ("block", Duration::from_micros(1500)),
        ("initial", Duration::ZERO),
        ("initial", Duration::from_micros(1500)),
        ("initial", Duration::from_secs(31)),
        ("max", Duration::from_micros(61_500)),
        ("max", Duration::from_secs(31)),
        ("max", Duration::from_millis(59)),
        ("cooldown", Duration::ZERO),
        ("cooldown", Duration::from_micros(1500)),
        ("cooldown", Duration::from_secs(301)),
    ] {
        let mut opts = options(&root.0, Path::new(HOST));
        match field {
            "block" => opts.block_timeout = bad,
            "initial" => opts.initial_backoff = bad,
            "max" => opts.max_backoff = bad,
            "cooldown" => opts.cooldown = bad,
            _ => unreachable!(),
        }
        assert!(
            AudioMixer::with_plugin_host(48_000, 2, opts).is_err(),
            "{field}: {bad:?}"
        );
    }
    let mut opts = options(&root.0, Path::new(HOST));
    opts.max_auto_restarts = 4;
    assert!(AudioMixer::with_plugin_host(48_000, 2, opts).is_err());
    for binary in [root.0.join("missing"), root.0.clone()] {
        let mut mixer = AudioMixer::with_plugin_host(48_000, 2, options(&root.0, &binary)).unwrap();
        mixer
            .add_source(source("source", vec![slot("fx", "mock.gain")]))
            .unwrap();
        let status = until(|| {
            let status = row(&mixer, "source", "fx");
            (status.state == State::Unavailable).then_some(status)
        });
        assert_eq!(status.failure, Some(Failure::HostUnavailable));
        assert_eq!(status.recovery, Recovery::Idle);
        assert_eq!(status.retry_in_ms, None);
        assert!(!status.can_restart);
        assert!(!mixer.audio_plugin_status().available);
    }

    let mut opts = options(&root.0, Path::new(HOST));
    opts.cooldown = Duration::from_millis(400);
    let mut mixer = AudioMixer::with_plugin_host(48_000, 2, opts).unwrap();
    mixer
        .add_source(source("source", vec![slot("fx", "mock.crash")]))
        .unwrap();
    let input = [0.125, -0.0];
    let initial = until(|| {
        let status = row(&mixer, "source", "fx");
        (status.state == State::Starting).then_some(status)
    });
    assert!(!initial.can_restart);
    let coalesced = mixer.restart_audio_plugin_host("source", "fx").unwrap();
    assert_eq!(coalesced.slots, [initial]);
    let mut delays = Vec::new();
    for (attempt, backoff) in [(0, 60), (1, 120), (2, 150)] {
        let start = Instant::now();
        let scheduled = until(|| {
            assert_bits(&mixer.process_source("source", &input).unwrap(), &input);
            let status = row(&mixer, "source", "fx");
            (status.recovery == Recovery::Scheduled && status.auto_restart_attempts == attempt)
                .then_some(status)
        });
        assert_eq!(scheduled.state, State::BypassedCrashed);
        assert_eq!(scheduled.failure, Some(Failure::Crashed));
        let remaining = scheduled.retry_in_ms.unwrap();
        assert!((1..=backoff).contains(&remaining));
        assert!(scheduled.can_restart);
        let observed = Instant::now();
        until(|| (row(&mixer, "source", "fx").auto_restart_attempts == attempt + 1).then_some(()));
        assert!(
            observed.elapsed() + Duration::from_millis(2)
                >= Duration::from_millis(remaining.into())
        );
        delays.push(start.elapsed());
    }
    assert!(delays.into_iter().sum::<Duration>() >= Duration::from_millis(300));
    let cooldown = until(|| {
        assert_bits(&mixer.process_source("source", &input).unwrap(), &input);
        let status = row(&mixer, "source", "fx");
        (status.recovery == Recovery::Cooldown).then_some(status)
    });
    assert_eq!(cooldown.auto_restart_attempts, 3);
    assert!((1..=400).contains(&cooldown.retry_in_ms.unwrap()));
    assert!(!cooldown.can_restart);
    assert_eq!(
        mixer
            .restart_audio_plugin_host("source", "fx")
            .unwrap_err()
            .to_string(),
        "Audio plugin host restart unavailable"
    );
    let exhausted = until(|| {
        let status = row(&mixer, "source", "fx");
        (status.recovery == Recovery::Exhausted).then_some(status)
    });
    assert_eq!(exhausted.auto_restart_attempts, 3);
    assert_eq!(exhausted.retry_in_ms, None);
    assert!(exhausted.can_restart);
    let queued = mixer.restart_audio_plugin_host("source", "fx").unwrap();
    assert_eq!(queued.slots[0].state, State::BypassedCrashed);
    assert_eq!(queued.slots[0].recovery, Recovery::Starting);
    assert_eq!(queued.slots[0].auto_restart_attempts, 0);
    assert_eq!(queued.slots[0].retry_in_ms, None);
    assert!(!queued.slots[0].can_restart);
    assert_eq!(
        mixer.restart_audio_plugin_host("source", "fx").unwrap(),
        queued
    );
    approach(&mut mixer, "source", "fx", &input, State::BypassedCrashed);
    drop(mixer);

    let compiled = compile_peer(&root.0);
    let peer = Peer::new(&root.0, &compiled, "recover");
    let mut mixer = AudioMixer::with_plugin_host(48_000, 2, peer.options()).unwrap();
    let mut saved = slot("fx", "mock.stateful");
    saved.state_b64 = Some("Zg==".into());
    mixer.add_source(source("source", vec![saved])).unwrap();
    assert_bits(
        &approach(&mut mixer, "source", "fx", &input, State::Active),
        &[0.0625, -0.0],
    );
    assert_eq!(row(&mixer, "source", "fx").auto_restart_attempts, 1);
    mixer.set_muted("source", true).unwrap();
    for _ in 0..32 {
        let output = mixer.process_source("source", &input).unwrap();
        assert!(output.iter().all(|&sample| sample == 0.0));
    }
    assert_eq!(row(&mixer, "source", "fx").auto_restart_attempts, 1);
    mixer.set_muted("source", false).unwrap();
    for commits in 2..=32 {
        assert_bits(
            &mixer.process_source("source", &input).unwrap(),
            &[0.0625, -0.0],
        );
        assert_eq!(
            row(&mixer, "source", "fx").auto_restart_attempts,
            u8::from(commits < 32)
        );
    }
    let events = peer.events();
    for generation in [1, 2] {
        let restored = format!("state {generation} Zg==");
        let first = format!("process {generation} mock.stateful 1 1");
        let restored = events.iter().position(|event| event == &restored).unwrap();
        let first = events.iter().position(|event| event == &first).unwrap();
        assert!(restored < first);
    }
    assert_eq!(peer.processes().len(), 33);
    drop(mixer);
    peer.assert_clean();
}

#[test]
fn mixer_chain_runs_before_fanout_and_preserves_empty_chain() {
    let root = Temp::new();
    let mut opts = options(&root.0, Path::new(HOST));
    opts.initial_backoff = Duration::from_secs(2);
    opts.max_backoff = opts.initial_backoff;
    let mut mixer = AudioMixer::with_plugin_host(48_000, 2, opts).unwrap();
    mixer
        .add_source(source(
            "chain",
            vec![slot("invert", "mock.invert"), slot("bad", "mock.crash")],
        ))
        .unwrap();
    let dry = [0.125, -0.25, -0.375, 0.5];
    let wet = [-0.125, 0.25, 0.375, -0.5];
    until(|| {
        let (buses, tracks) = mixer
            .mix_with_record_tracks(&[("chain", &dry)], 0b11)
            .unwrap();
        if row(&mixer, "chain", "invert").state == State::Active
            && row(&mixer, "chain", "bad").state == State::BypassedCrashed
        {
            for bus in [AudioBus::Monitor, AudioBus::Stream, AudioBus::Record] {
                assert_bits(buses.bus(bus), &wet);
            }
            assert_eq!(tracks.len(), 2);
            for track in tracks {
                assert_bits(&track, &wet);
            }
            Some(())
        } else {
            None
        }
    });
    let mut disabled = slot("disabled", "mock.invert");
    disabled.enabled = false;
    mixer
        .add_source(source(
            "unusable",
            vec![disabled, slot("unsupported", "unknown.instrument")],
        ))
        .unwrap();
    assert_bits(&mixer.process_source("unusable", &dry).unwrap(), &dry);
    assert_eq!(row(&mixer, "unusable", "disabled").state, State::Disabled);
    assert_eq!(
        row(&mixer, "unusable", "unsupported").failure,
        Some(Failure::PluginUnavailable)
    );

    let mut legacy = AudioMixer::new(48_000, 2);
    let dry_config = source("dry", Vec::new());
    assert!(AudioSourceConfig::default().plugin_chain.is_empty());
    legacy.add_source(dry_config.clone()).unwrap();
    mixer.add_source(dry_config).unwrap();
    assert_bits(
        &mixer.process_source("dry", &dry).unwrap(),
        &legacy.process_source("dry", &dry).unwrap(),
    );
    assert!(!mixer
        .audio_plugin_status()
        .slots
        .iter()
        .any(|row| row.source_id == "dry"));
    drop(mixer);

    let compiled = compile_peer(&root.0);
    for mode in ["chunks", "budget"] {
        let peer = Peer::new(&root.0, &compiled, mode);
        let mut opts = peer.options();
        opts.block_timeout = Duration::from_millis(250);
        let mut mixer = AudioMixer::with_plugin_host(48_000, 2, opts).unwrap();
        mixer
            .add_source(source(
                "large",
                vec![slot("first", "mock.gain"), slot("second", "mock.invert")],
            ))
            .unwrap();
        until(|| {
            mixer.process_source("large", &dry).unwrap();
            (row(&mixer, "large", "first").state == State::Active
                && row(&mixer, "large", "second").state == State::Active)
                .then_some(())
        });
        let count = peer.processes().len();
        mixer.set_muted("large", true).unwrap();
        let output = mixer.process_source("large", &dry).unwrap();
        assert!(output.iter().all(|&sample| sample == 0.0));
        assert_eq!(peer.processes().len(), count);
        mixer.set_muted("large", false).unwrap();

        // The budget fixture delays the next full chunk only. Warm-up uses a tiny block.
        let mut input = vec![0.125; 8192 * 2 + 6];
        *input.last_mut().unwrap() = -0.25;
        let start = Instant::now();
        let (buses, tracks) = mixer
            .mix_with_record_tracks(&[("large", &input)], 0b11)
            .unwrap();
        let events = peer.processes();
        let delta: Vec<_> = events[count..]
            .iter()
            .map(|event| event.split_whitespace().skip(2).collect::<Vec<_>>())
            .collect();
        let expected: Vec<_> = if mode == "chunks" {
            assert_eq!(
                delta
                    .iter()
                    .map(|fields| (fields[0], fields[2]))
                    .collect::<Vec<_>>(),
                [
                    ("mock.gain", "8192"),
                    ("mock.invert", "8192"),
                    ("mock.gain", "3"),
                    ("mock.invert", "3"),
                ]
            );
            input.iter().map(|sample| -sample * 0.5).collect()
        } else {
            assert!(start.elapsed() < Duration::from_millis(500));
            assert_eq!(
                delta
                    .iter()
                    .map(|fields| (fields[0], fields[2]))
                    .collect::<Vec<_>>(),
                [
                    ("mock.gain", "8192"),
                    ("mock.invert", "8192"),
                    ("mock.gain", "3"),
                ]
            );
            assert_eq!(row(&mixer, "large", "first").state, State::BypassedTimeout);
            assert_eq!(row(&mixer, "large", "second").state, State::Active);
            input[..8192 * 2]
                .iter()
                .map(|sample| -sample * 0.5)
                .chain(input[8192 * 2..].iter().copied())
                .collect()
        };
        assert_bits(buses.bus(AudioBus::Stream), &expected);
        for track in tracks {
            assert_bits(&track, &expected);
        }
        drop(mixer);
        peer.assert_clean();
    }
}
