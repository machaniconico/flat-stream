use flat_capture::browser_host::{
    read_browser_frame, read_browser_frame_with_format, read_browser_pcm,
    with_browser_ring_read_hook_for_test, BrowserFrame, BrowserHostError, BrowserPcmBlock,
    BrowserRingReadPoint, BrowserSessionDir, BrowserVideoFormat,
};
use serde_json::{json, Value};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const GENERATION: u64 = 7;
const EPOCH: u64 = 11;
const SIDE: u32 = 64;
const AUDIO_NS: u64 = 10_000_000;
const VIDEO_NS: u64 = 1_000_000_000;
const MAX_SAFE: u64 = 9_007_199_254_740_991;
const PAYLOAD: usize = 64 * 64 * 4;
const HOST: &str = env!("CARGO_BIN_EXE_flat_browser_host");
static NEXT_ROOT: AtomicU64 = AtomicU64::new(0);

type ReadVideo = fn(
    &Path,
    u64,
    u32,
    u32,
    u64,
    BrowserVideoFormat,
) -> Result<Option<BrowserFrame>, BrowserHostError>;
type ReadPcm = fn(&Path, u64, u64, u64) -> Result<Vec<BrowserPcmBlock>, BrowserHostError>;

struct Ring {
    session: BrowserSessionDir,
    root: PathBuf,
}

impl Ring {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "flat-p6a2-host-{}-{}",
            std::process::id(),
            NEXT_ROOT.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir(&root).expect("create test root");
        let session = BrowserSessionDir::create(&root).expect("create private session");
        Self { session, root }
    }

    fn path(&self) -> &Path {
        self.session.path()
    }
}

impl Drop for Ring {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct Wire {
    child: Child,
    stdin: ChildStdin,
    replies: Receiver<String>,
    stdout_reader: Option<JoinHandle<()>>,
    next_id: u64,
}

impl Wire {
    fn start(dir: &Path, synthetic: bool) -> Self {
        let executable = std::env::var_os("FLAT_STREAM_S7_BROWSER_HOST")
            .map_or_else(|| PathBuf::from(HOST), PathBuf::from);
        assert!(executable.is_absolute());
        let mut command = Command::new(executable);
        command.arg("--stdio").arg("--session-dir").arg(dir);
        if synthetic {
            command.arg("--synthetic");
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("start browser host");
        let stdin = child.stdin.take().expect("child stdin");
        let stdout = child.stdout.take().expect("child stdout");
        let (send, replies) = mpsc::channel();
        let stdout_reader = thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                if send.send(line.expect("read JSON-RPC reply")).is_err() {
                    break;
                }
            }
        });
        let mut wire = Self {
            child,
            stdin,
            replies,
            stdout_reader: Some(stdout_reader),
            next_id: 1,
        };
        let mode = if synthetic { "synthetic" } else { "native" };
        wire.result(
            "hello",
            json!({"version": 1}),
            json!({"version": 1, "mode": mode}),
        );
        wire
    }

    fn send(&mut self, raw: &[u8]) -> Value {
        self.stdin.write_all(raw).expect("send JSON-RPC line");
        self.stdin
            .write_all(b"\n")
            .expect("terminate JSON-RPC line");
        self.stdin.flush().expect("flush JSON-RPC line");
        let line = self
            .replies
            .recv_timeout(Duration::from_secs(10))
            .expect("JSON-RPC reply");
        serde_json::from_str(&line).expect("valid response JSON")
    }

    fn call(&mut self, method: &str, params: Value) -> (u64, Value) {
        let id = self.next_id;
        self.next_id += 1;
        let request = json!({"jsonrpc":"2.0", "id": id, "method": method, "params": params});
        (id, self.send(request.to_string().as_bytes()))
    }

    fn result(&mut self, method: &str, params: Value, result: Value) {
        let (id, reply) = self.call(method, params);
        assert_eq!(
            reply,
            json!({"jsonrpc":"2.0", "id": id, "result": result}),
            "{method}"
        );
    }

    fn error(&mut self, method: &str, params: Value, code: i32, message: &str) {
        let (id, reply) = self.call(method, params);
        assert_eq!(
            reply,
            json!({"jsonrpc":"2.0", "id": id, "error": {"code": code, "message": message}}),
            "{method}"
        );
    }
}

impl Drop for Wire {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(reader) = self.stdout_reader.take() {
            reader.join().expect("join child stdout reader");
        }
    }
}

fn open_params(generation: u64) -> Value {
    json!({
        "generation": generation, "width": SIDE, "height": SIDE, "fps": 30,
        "source": {"kind": "https", "url": "https://example.com"}
    })
}

fn extended_params(css: &str, audio: bool) -> Value {
    let mut params = open_params(GENERATION);
    params["video_format"] = json!(2);
    params["css"] = json!(css);
    params["audio_ring"] = json!(audio);
    params
}

fn assert_empty(dir: &Path) {
    assert_eq!(fs::read_dir(dir).expect("list session").count(), 0);
}

fn video_bytes(generation: u64, seq: u64, format: u32, first: [u8; 4]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(PAYLOAD + 48);
    bytes.extend(b"FSBR");
    bytes.extend(1_u16.to_le_bytes());
    bytes.extend(48_u16.to_le_bytes());
    bytes.extend(generation.to_le_bytes());
    bytes.extend(seq.to_le_bytes());
    bytes.extend(SIDE.to_le_bytes());
    bytes.extend(SIDE.to_le_bytes());
    bytes.extend((SIDE * 4).to_le_bytes());
    bytes.extend(format.to_le_bytes());
    bytes.extend((PAYLOAD as u64).to_le_bytes());
    for _ in 0..PAYLOAD / 4 {
        bytes.extend(first);
    }
    bytes
}

fn pcm_bytes(generation: u64, epoch: u64, seq: u64, samples: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(48 + samples.len() * 4);
    bytes.extend(b"FSBA");
    bytes.extend(1_u16.to_le_bytes());
    bytes.extend(48_u16.to_le_bytes());
    bytes.extend(generation.to_le_bytes());
    bytes.extend(epoch.to_le_bytes());
    bytes.extend(seq.to_le_bytes());
    bytes.extend(48_000_u32.to_le_bytes());
    bytes.extend(2_u16.to_le_bytes());
    bytes.extend(1_u16.to_le_bytes());
    bytes.extend(
        u32::try_from(samples.len() / 2)
            .expect("frames")
            .to_le_bytes(),
    );
    bytes.extend(
        u32::try_from(samples.len() * 4)
            .expect("payload length")
            .to_le_bytes(),
    );
    for sample in samples {
        bytes.extend(sample.to_le_bytes());
    }
    bytes
}

fn video_slot(dir: &Path, seq: u64) -> PathBuf {
    dir.join(format!("slot-{}.fsbr", (seq - 1) % 3))
}

fn pcm_slot(dir: &Path, seq: u64) -> PathBuf {
    dir.join(format!("audio-{}.fsba", (seq - 1) % 8))
}

fn write_private(path: &Path, bytes: &[u8]) {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(path)
        .expect("create ring fixture")
        .write_all(bytes)
        .expect("write ring fixture");
}

fn read_video(dir: &Path, last: u64) -> Result<Option<BrowserFrame>, BrowserHostError> {
    let read: ReadVideo = read_browser_frame_with_format;
    read(
        dir,
        GENERATION,
        SIDE,
        SIDE,
        last,
        BrowserVideoFormat::Premultiplied,
    )
}

fn audio(dir: &Path, epoch: u64, last: u64) -> Vec<BrowserPcmBlock> {
    let read: ReadPcm = read_browser_pcm;
    read(dir, GENERATION, epoch, last).expect("read audio ring")
}

fn pixel(x: u32, y: u32, generation: u64, seq: u64, css: &str) -> [u8; 4] {
    let [r, g, b, a] = if css.is_empty() {
        [0; 4]
    } else {
        css.bytes()
            .fold(2_166_136_261_u32, |h, byte| {
                (h ^ u32::from(byte)).wrapping_mul(16_777_619)
            })
            .to_le_bytes()
    };
    let base = [0_u8, 64, 128, 255][(x % 4) as usize];
    let alpha = if matches!(x % 4, 1 | 2) {
        base.wrapping_add(a)
    } else {
        base
    };
    let premul = |color: u8| ((u16::from(color) * u16::from(alpha) + 127) / 255) as u8;
    [
        premul(((u64::from(x) + seq) as u8).wrapping_add(r)),
        premul(((u64::from(y) + generation) as u8).wrapping_add(g)),
        premul(((x + y + 17) as u8).wrapping_add(b)),
        alpha,
    ]
}

#[test]
fn legacy_video_open_and_read_still_reject_format_two() {
    let ring = Ring::new();
    let dir = ring.path();
    let mut host = Wire::start(dir, true);
    host.result(
        "open",
        open_params(GENERATION),
        json!({"generation": GENERATION}),
    );
    assert_empty(dir);
    host.result("step", json!({"now_ns": 0}), json!({"seq": 1}));
    let frame = read_browser_frame(dir, GENERATION, SIDE, SIDE, 0)
        .expect("legacy ring")
        .expect("frame");
    assert_eq!(&frame.rgba[..8], &[1, 7, 17, 255, 2, 7, 18, 255]);
    write_private(
        &video_slot(dir, 2),
        &video_bytes(GENERATION, 2, 2, [23, 17, 19, 255]),
    );
    let opaque =
        read_browser_frame_with_format(dir, GENERATION, SIDE, SIDE, 0, BrowserVideoFormat::Opaque)
            .expect("explicit opaque")
            .expect("legacy frame");
    let legacy = read_browser_frame(dir, GENERATION, SIDE, SIDE, 0)
        .expect("legacy read")
        .expect("legacy frame");
    assert_eq!(opaque.seq, 1);
    assert_eq!((opaque.seq, opaque.rgba), (legacy.seq, legacy.rgba));
    assert!(read_browser_frame(dir, GENERATION, SIDE, SIDE, 1)
        .expect("filtered old read")
        .is_none());
    assert!(read_browser_frame_with_format(
        dir,
        GENERATION,
        SIDE,
        SIDE,
        1,
        BrowserVideoFormat::Opaque
    )
    .expect("filtered explicit read")
    .is_none());
}

#[test]
fn premultiplied_slots_reject_malformed_and_fall_back_by_sequence() {
    let ring = Ring::new();
    let dir = ring.path();
    let mut valid = video_bytes(GENERATION, 1, 2, [1, 1, 1, 1]);
    let expected = [
        0, 0, 0, 0, 1, 1, 1, 1, 254, 254, 254, 254, 255, 255, 255, 255,
    ];
    valid[48..64].copy_from_slice(&expected);
    write_private(&video_slot(dir, 1), &valid);

    let candidate_path = video_slot(dir, 2);
    let mut bad = vec![
        video_bytes(GENERATION, 2, 0, [0; 4]),
        video_bytes(GENERATION, 2, 1, [255; 4]),
        video_bytes(GENERATION, 2, 3, [0; 4]),
        video_bytes(GENERATION + 1, 2, 2, [0; 4]),
        video_bytes(GENERATION, 3, 2, [0; 4]), // Wrong slot.
        video_bytes(GENERATION, 2, 2, [1, 0, 0, 0]),
    ];
    for rgb in 0..3 {
        let mut invalid_pixel = [254; 4];
        invalid_pixel[rgb] += 1;
        bad.push(video_bytes(GENERATION, 2, 2, invalid_pixel));
    }
    let mut short = video_bytes(GENERATION, 2, 2, [0; 4]);
    short.pop();
    let mut long = video_bytes(GENERATION, 2, 2, [0; 4]);
    long.push(0);
    bad.extend([short, long]);
    for (case, bytes) in bad.iter().enumerate() {
        write_private(&candidate_path, bytes);
        let frame = read_video(dir, 0)
            .expect("malformed slot is a miss")
            .expect("fallback");
        assert_eq!(frame.seq, 1, "case {case}");
        assert_eq!(&frame.rgba[..16], &expected);
        assert!(
            read_video(dir, 1).expect("no newer valid frame").is_none(),
            "case {case}"
        );
        fs::remove_file(&candidate_path).expect("remove candidate");
    }
    write_private(
        &video_slot(dir, MAX_SAFE),
        &video_bytes(GENERATION, MAX_SAFE, 2, [1; 4]),
    );
    assert_eq!(
        read_video(dir, 1)
            .expect("max seq")
            .expect("valid max seq")
            .seq,
        MAX_SAFE
    );
    assert!(read_video(dir, MAX_SAFE)
        .expect("never replay max seq")
        .is_none());
}

#[test]
fn synthetic_css_changes_color_and_alpha_for_the_same_generation() {
    let mut frames = Vec::new();
    for css in ["", "a{opacity:.5}", "a{opacity:.7}"] {
        let ring = Ring::new();
        let mut host = Wire::start(ring.path(), true);
        host.result(
            "open",
            extended_params(css, true),
            json!({"generation": GENERATION}),
        );
        host.result("step", json!({"now_ns": 0}), json!({"seq": 1}));
        let frame = read_video(ring.path(), 0)
            .expect("read CSS frame")
            .expect("first frame");
        assert_eq!(frame.seq, 1);
        for (x, rgba) in (0..=3).zip(frame.rgba.chunks_exact(4)) {
            assert_eq!(rgba, &pixel(x, 0, GENERATION, 1, css));
        }
        frames.push(frame.rgba[..16].to_vec());
    }
    for (i, first) in frames.iter().enumerate() {
        for second in &frames[i + 1..] {
            assert_ne!(&first[4..7], &second[4..7]);
            assert_ne!(first[7], second[7]);
        }
    }
}

#[test]
fn open_rejects_invalid_css_without_committing_or_echoing() {
    let ring = Ring::new();
    let mut host = Wire::start(ring.path(), true);
    for css in [
        json!(null),
        json!(42),
        json!("x".repeat(65_537)),
        json!("p6a2-private\0"),
    ] {
        let mut params = extended_params("", true);
        params["css"] = css;
        host.error("open", params, -32602, "invalid_params");
        assert_empty(ring.path());
    }
    let mut opaque = extended_params("p6a2-private", true);
    opaque["video_format"] = json!(1);
    host.error("open", opaque, -32602, "invalid_params");
    let mut unknown = extended_params("", true);
    unknown["extra"] = json!("p6a2-private");
    host.error("open", unknown, -32602, "invalid_params");
    let invalid = host
        .send(b"{\"jsonrpc\":\"2.0\",\"id\":99,\"method\":\"open\",\"params\":{\"css\":\"\xff\"}}");
    assert_eq!(
        invalid,
        json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"parse_error"}})
    );
    assert_empty(ring.path());
    let css = format!("\u{feff}\r\n{} ", "é".repeat(32_765));
    assert_eq!(css.len(), 65_536);
    host.result(
        "open",
        extended_params(&css, true),
        json!({"generation": GENERATION}),
    );
    assert_empty(ring.path());
}

#[test]
fn video_suspension_preserves_document_and_sequence() {
    let ring = Ring::new();
    let dir = ring.path();
    let mut host = Wire::start(dir, true);
    host.result(
        "open",
        extended_params("", true),
        json!({"generation": GENERATION}),
    );
    host.result("step", json!({"now_ns": 0}), json!({"seq": 1}));
    let before = fs::read(video_slot(dir, 1)).expect("initial commit");
    for _ in 0..2 {
        host.result("set_visibility", json!({"active": false}), json!({}));
    }
    host.error(
        "set_visibility",
        json!({"active": 0}),
        -32602,
        "invalid_params",
    );
    host.result("step", json!({"now_ns": VIDEO_NS}), json!({"seq": 1}));
    assert_eq!(fs::read_dir(dir).expect("paused session").count(), 1);
    assert_eq!(fs::read(video_slot(dir, 1)).expect("paused commit"), before);
    for _ in 0..2 {
        host.result("set_visibility", json!({"active": true}), json!({}));
    }
    host.result("step", json!({"now_ns": 2 * VIDEO_NS}), json!({"seq": 2}));
    let resumed = read_video(dir, 1)
        .expect("read resumed ring")
        .expect("resumed frame");
    assert_eq!(resumed.seq, 2);
    assert_eq!(&resumed.rgba[12..16], &pixel(3, 0, GENERATION, 2, ""));
}

#[test]
fn extension_keys_are_top_level_only_and_reuse_existing_error_codes() {
    let ring = Ring::new();
    let mut legacy = Wire::start(ring.path(), true);
    legacy.error(
        "audio_gate",
        json!({"epoch":1,"enabled":true}),
        -32003,
        "invalid_state",
    );
    legacy.error("audio_step", json!({"now_ns":0}), -32003, "invalid_state");
    for (key, value) in [
        ("css", json!("a{}")),
        ("video_format", json!(2)),
        ("audio_ring", json!(true)),
    ] {
        let mut params = open_params(GENERATION);
        params["source"][key] = value;
        legacy.error("open", params, -32602, "invalid_params");
        assert_empty(ring.path());
    }
    legacy.result(
        "open",
        open_params(GENERATION),
        json!({"generation": GENERATION}),
    );
    assert_empty(ring.path());
    legacy.error(
        "set_visibility",
        json!({"active":false}),
        -32003,
        "invalid_state",
    );
    legacy.error(
        "audio_gate",
        json!({"epoch":1,"enabled":true}),
        -32003,
        "invalid_state",
    );
    legacy.error("audio_step", json!({"now_ns":0}), -32003, "invalid_state");
    legacy.result("step", json!({"now_ns":0}), json!({"seq":1}));
    assert!(fs::read_dir(ring.path())
        .expect("legacy commits")
        .all(|entry| {
            !entry
                .expect("slot")
                .file_name()
                .to_string_lossy()
                .starts_with("audio-")
        }));

    let extended = Ring::new();
    let mut host = Wire::start(extended.path(), true);
    let mut params = extended_params("a{}", true);
    params["generation"] = json!(MAX_SAFE + 1);
    host.error("open", params.clone(), -32602, "invalid_params");
    params["generation"] = json!(MAX_SAFE);
    host.result("open", params, json!({"generation": MAX_SAFE}));
    assert_empty(extended.path());
}

#[test]
fn pcm_ring_is_bounded_sequenced_and_sanitized() {
    let ring = Ring::new();
    let dir = ring.path();
    let mut host = Wire::start(dir, true);
    host.result(
        "open",
        extended_params("", true),
        json!({"generation": GENERATION}),
    );
    host.result(
        "audio_gate",
        json!({"epoch":EPOCH,"enabled":true}),
        json!({"epoch":EPOCH}),
    );
    host.result("audio_step", json!({"now_ns":0}), json!({"seq":1}));
    host.result("audio_step", json!({"now_ns":AUDIO_NS-1}), json!({"seq":1}));
    for seq in 2..=10 {
        host.result(
            "audio_step",
            json!({"now_ns":(seq-1)*AUDIO_NS}),
            json!({"seq":seq}),
        );
    }
    assert_eq!(fs::read_dir(dir).expect("PCM slots").count(), 8);
    let blocks = audio(dir, EPOCH, 0);
    assert_eq!(
        blocks.iter().map(|b| b.seq).collect::<Vec<_>>(),
        (3..=10).collect::<Vec<_>>()
    );
    for block in blocks {
        assert_eq!(
            (block.generation, block.epoch, block.samples.len()),
            (GENERATION, EPOCH, 960)
        );
        let pair = if block.seq % 2 == 1 {
            [0.25, -0.125]
        } else {
            [-0.25, 0.125]
        };
        assert!(block.samples.chunks_exact(2).all(|frame| frame == pair));
        let raw = fs::read(pcm_slot(dir, block.seq)).expect("wire PCM block");
        assert_eq!(
            raw,
            pcm_bytes(GENERATION, EPOCH, block.seq, &pair.repeat(480))
        );
        assert_eq!(raw.len(), 3_888);
    }
    fs::remove_file(pcm_slot(dir, 8)).expect("introduce seq gap");
    assert_eq!(
        audio(dir, EPOCH, 0)
            .iter()
            .map(|b| b.seq)
            .collect::<Vec<_>>(),
        [9, 10]
    );
    assert_eq!(audio(dir, EPOCH, 9)[0].seq, 10);
    assert!(audio(dir, EPOCH, 10).is_empty());

    let malformed = Ring::new();
    let dir = malformed.path();
    let original = [
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        0.0,
        -0.0,
        f32::from_bits(1),
        -f32::from_bits(1),
        2.0,
        -2.0,
        0.25,
    ];
    write_private(
        &pcm_slot(dir, 1),
        &pcm_bytes(GENERATION, EPOCH, 1, &original),
    );
    write_private(
        &pcm_slot(dir, 2),
        &pcm_bytes(GENERATION, EPOCH, 2, &[0.25, -0.125]),
    );
    let good = pcm_bytes(GENERATION, EPOCH, 3, &[0.5, -0.5]);
    let mut malformed_slots = vec![
        pcm_bytes(GENERATION, EPOCH, 3, &[]),
        pcm_bytes(GENERATION, EPOCH, 3, &[0.25; 962]),
        pcm_bytes(GENERATION + 1, EPOCH, 3, &[0.25; 2]),
        pcm_bytes(GENERATION, EPOCH + 1, 3, &[0.25; 2]),
        pcm_bytes(GENERATION, EPOCH, 4, &[0.25; 2]),
        good[..good.len() - 1].to_vec(),
        [good.as_slice(), &[0]].concat(),
    ];
    for (offset, value) in [(32, 0), (36, 1), (38, 2), (44, 7)] {
        let mut invalid = good.clone();
        invalid[offset] = value;
        malformed_slots.push(invalid);
    }
    for bytes in malformed_slots {
        let slot = pcm_slot(dir, 3);
        write_private(&slot, &bytes);
        let blocks = audio(dir, EPOCH, 0);
        assert_eq!(blocks.iter().map(|b| b.seq).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(
            blocks[0]
                .samples
                .iter()
                .map(|value| value.to_bits())
                .collect::<Vec<_>>(),
            [0.0_f32, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, -1.0, 0.25].map(f32::to_bits)
        );
        assert_eq!(blocks[1].samples, [0.25, -0.125]);
        fs::remove_file(slot).expect("remove malformed audio");
    }
}

#[test]
fn audio_gate_is_epoch_scoped_and_never_replays_buffered_pcm() {
    let ring = Ring::new();
    let dir = ring.path();
    let mut host = Wire::start(dir, true);
    host.result(
        "open",
        extended_params("", true),
        json!({"generation": GENERATION}),
    );
    host.result("audio_step", json!({"now_ns":0}), json!({"seq":0}));
    assert_empty(dir);
    host.result("step", json!({"now_ns":0}), json!({"seq":1}));
    assert!(audio(dir, EPOCH, 0).is_empty());
    host.result(
        "audio_gate",
        json!({"epoch":EPOCH,"enabled":true}),
        json!({"epoch":EPOCH}),
    );
    for invalid in [
        json!({"epoch":EPOCH,"enabled":true}),
        json!({"epoch":EPOCH-1,"enabled":false}),
        json!({"epoch":MAX_SAFE+1,"enabled":true}),
        json!({"epoch":EPOCH+1,"enabled":null}),
        json!({"epoch":EPOCH+1,"enabled":true,"extra":true}),
    ] {
        host.error("audio_gate", invalid, -32602, "invalid_params");
    }
    host.result("audio_step", json!({"now_ns":0}), json!({"seq":1}));
    host.result("audio_step", json!({"now_ns":AUDIO_NS}), json!({"seq":2}));
    host.error(
        "audio_step",
        json!({"now_ns":AUDIO_NS-1}),
        -32602,
        "invalid_params",
    );
    host.error(
        "audio_step",
        json!({"now_ns":MAX_SAFE+1}),
        -32602,
        "invalid_params",
    );
    assert_eq!(
        read_video(dir, 0)
            .expect("video unaffected")
            .expect("first video")
            .seq,
        1
    );
    host.result(
        "audio_gate",
        json!({"epoch":EPOCH+1,"enabled":false}),
        json!({"epoch":EPOCH+1}),
    );
    host.result("audio_step", json!({"now_ns":VIDEO_NS}), json!({"seq":0}));
    assert!(audio(dir, EPOCH + 1, 0).is_empty());
    host.result(
        "audio_gate",
        json!({"epoch":EPOCH+2,"enabled":true}),
        json!({"epoch":EPOCH+2}),
    );
    host.result("audio_step", json!({"now_ns":0}), json!({"seq":1}));
    let blocks = audio(dir, EPOCH + 2, 0);
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].samples[..2], [0.25, -0.125]);
    assert!(audio(dir, EPOCH + 2, 1).is_empty());
    assert_eq!(audio(dir, EPOCH, 0)[0].seq, 2);
    host.result(
        "audio_gate",
        json!({"epoch": MAX_SAFE, "enabled":true}),
        json!({"epoch":MAX_SAFE}),
    );
    host.error(
        "audio_gate",
        json!({"epoch":1,"enabled":true}),
        -32602,
        "invalid_params",
    );
}

#[test]
fn atomic_replace_is_a_slot_miss_on_each_read_window() {
    for point in [
        BrowserRingReadPoint::BeforeOpen,
        BrowserRingReadPoint::AfterOpen,
        BrowserRingReadPoint::BeforePayload,
    ] {
        for is_audio in [false, true] {
            let ring = Ring::new();
            let dir = ring.path();
            let (slot, old, new) = if is_audio {
                (
                    pcm_slot(dir, 1),
                    pcm_bytes(GENERATION, EPOCH, 1, &[0.25; 960]),
                    pcm_bytes(GENERATION, EPOCH, 9, &[-0.25; 960]),
                )
            } else {
                (
                    video_slot(dir, 1),
                    video_bytes(GENERATION, 1, 2, [1; 4]),
                    video_bytes(GENERATION, 4, 2, [4; 4]),
                )
            };
            write_private(&slot, &old);
            let replacement = slot.with_extension("tmp");
            write_private(&replacement, &new);
            let observed = std::rc::Rc::new(std::cell::Cell::new(false));
            let called = observed.clone();
            let target = slot.clone();
            let prepared = replacement.clone();
            with_browser_ring_read_hook_for_test(
                move |at, path| {
                    if at == point && path == target && !called.replace(true) {
                        if point == BrowserRingReadPoint::BeforeOpen {
                            fs::remove_file(path).expect("temporarily absent slot");
                        } else {
                            fs::rename(&prepared, path)
                                .expect("replace commit with share-delete reader");
                        }
                    }
                },
                || {
                    if is_audio {
                        let blocks = audio(dir, EPOCH, 0);
                        assert!(blocks.len() <= 1);
                        for block in blocks {
                            let sample = match block.seq {
                                1 => 0.25,
                                9 => -0.25,
                                n => panic!("unexpected sequence {n}"),
                            };
                            assert_eq!(block.samples, vec![sample; 960]);
                        }
                    } else if let Some(frame) =
                        read_video(dir, 0).expect("transient video collision")
                    {
                        assert!(matches!(frame.seq, 1 | 4));
                        assert_eq!(frame.rgba, vec![frame.seq as u8; PAYLOAD]);
                    }
                },
            );
            assert!(observed.get(), "{point:?} audio={is_audio}");
            if point == BrowserRingReadPoint::BeforeOpen {
                fs::rename(replacement, slot).expect("recover missing commit");
            }
            if is_audio {
                assert_eq!(audio(dir, EPOCH, 1)[0].seq, 9);
            } else {
                assert_eq!(
                    read_video(dir, 1)
                        .expect("read after replacement")
                        .expect("new frame")
                        .seq,
                    4
                );
            }
        }
    }
}

#[test]
fn ring_session_replacement_and_link_violations_fail_closed() {
    for (label, violate) in [
        ("hard link", hard_link as fn(&Path, &Path)),
        ("symbolic link", symbolic_link),
        ("special leaf", special_leaf),
        ("permissions", invalid_permissions),
    ] {
        for is_audio in [false, true] {
            let ring = Ring::new();
            let dir = ring.path();
            let external = ring.root.join("external");
            write_private(&external, b"sentinel must not be touched");
            if is_audio {
                write_private(
                    &pcm_slot(dir, 1),
                    &pcm_bytes(GENERATION, EPOCH, 1, &[0.25; 2]),
                );
                violate(&external, &pcm_slot(dir, 2));
                assert!(
                    read_browser_pcm(dir, GENERATION, EPOCH, 0).is_err(),
                    "{label}"
                );
            } else {
                write_private(&video_slot(dir, 1), &video_bytes(GENERATION, 1, 2, [1; 4]));
                violate(&external, &video_slot(dir, 2));
                assert!(read_video(dir, 0).is_err(), "{label}");
            }
            assert_eq!(
                fs::read(&external).expect("external file"),
                b"sentinel must not be touched"
            );
        }
    }

    let ring = Ring::new();
    let dir = ring.path();
    let moved = ring.root.join("displaced");
    fs::rename(dir, &moved).expect("remove live session from its name");
    assert!(read_video(dir, 0).is_err());
    assert!(read_browser_pcm(dir, GENERATION, EPOCH, 0).is_err());
    fs::rename(&moved, dir).expect("restore live session");
    for is_audio in [false, true] {
        let slot = if is_audio {
            pcm_slot(dir, 1)
        } else {
            video_slot(dir, 1)
        };
        let data = if is_audio {
            pcm_bytes(GENERATION, EPOCH, 1, &[0.25; 2])
        } else {
            video_bytes(GENERATION, 1, 2, [1; 4])
        };
        write_private(&slot, &data);
        with_browser_ring_read_hook_for_test(
            {
                let dir = dir.to_path_buf();
                let moved = moved.clone();
                let slot = slot.clone();
                move |at, path| {
                    if at == BrowserRingReadPoint::BeforeOpen && path == slot {
                        fs::rename(&dir, &moved).expect("displace checked session");
                        let mut options = fs::DirBuilder::new();
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::DirBuilderExt;
                            options.mode(0o700);
                        }
                        options
                            .recursive(false)
                            .create(&dir)
                            .expect("replace with empty session");
                    }
                }
            },
            || {
                if is_audio {
                    assert!(read_browser_pcm(dir, GENERATION, EPOCH, 0).is_err());
                } else {
                    assert!(read_video(dir, 0).is_err());
                }
            },
        );
        fs::remove_dir(dir).expect("remove substitution");
        fs::rename(&moved, dir).expect("restore original");
        fs::remove_file(slot).expect("remove fixture");
    }
}

fn hard_link(source: &Path, path: &Path) {
    fs::hard_link(source, path).expect("create external hard link");
}

#[cfg(unix)]
fn symbolic_link(source: &Path, path: &Path) {
    std::os::unix::fs::symlink(source, path).expect("create external symbolic link");
}

#[cfg(windows)]
fn symbolic_link(source: &Path, path: &Path) {
    let target = source.parent().expect("external directory");
    assert!(Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(path)
        .arg(target)
        .output()
        .expect("create junction")
        .status
        .success());
}

fn special_leaf(_: &Path, path: &Path) {
    fs::create_dir(path).expect("create non-regular leaf");
}

#[cfg(unix)]
fn invalid_permissions(_: &Path, path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    write_private(path, b"invalid permissions");
    fs::set_permissions(path, fs::Permissions::from_mode(0o644)).expect("broaden permissions");
}

#[cfg(windows)]
fn invalid_permissions(_: &Path, path: &Path) {
    write_private(path, b"invalid permissions");
    assert!(Command::new("icacls")
        .arg(path)
        .args(["/grant", "*S-1-1-0:(R)"])
        .output()
        .expect("broaden ACL")
        .status
        .success());
}
