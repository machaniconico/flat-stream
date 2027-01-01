use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    mpsc::{self, Receiver, Sender},
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use flat_capture::browser_host::{read_browser_frame, BrowserFrame, BrowserHostError, BrowserSessionDir};
use serde_json::{json, Value};

const MAX_LINE: usize = 6_295_552;
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;
const PERIOD_30: u64 = 33_333_334;
const WATCHDOG: Duration = Duration::from_secs(20);
static NEXT_ROOT: AtomicU64 = AtomicU64::new(0);

struct TempRoot(PathBuf);

impl TempRoot {
    fn new() -> Self {
        let base = std::env::temp_dir().canonicalize().unwrap();
        loop {
            let index = NEXT_ROOT.fetch_add(1, Ordering::Relaxed);
            let path = base.join(format!("flat-browser-s7-{}-{index}", std::process::id()));
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            match builder.create(&path) {
                Ok(()) => return Self(path.canonicalize().unwrap()),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create test root: {error}"),
            }
        }
    }
    fn session(&self) -> BrowserSessionDir {
        BrowserSessionDir::create(&self.0).unwrap()
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

type StdinWrite = (Vec<u8>, Sender<std::io::Result<()>>);

struct Host {
    child: Child,
    input: Option<Sender<StdinWrite>>,
    output: Receiver<std::io::Result<Option<String>>>,
    io_threads: [Option<JoinHandle<()>>; 2],
    next_id: u64,
    status: Option<ExitStatus>,
}

impl Host {
    fn spawn(session: &BrowserSessionDir) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_flat_browser_host"))
            .arg("--stdio").arg("--session-dir").arg(session.path()).arg("--synthetic")
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null())
            .spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let (input, writes) = mpsc::channel::<(Vec<u8>, Sender<std::io::Result<()>>)>();
        let (reads, output) = mpsc::channel();
        let writer = thread::spawn(move || {
            for (bytes, done) in writes {
                let result = stdin.write_all(&bytes).and_then(|()| stdin.flush());
                let stopped = result.is_err();
                let _ = done.send(result);
                if stopped { break; }
            }
        });
        let reader = thread::spawn(move || loop {
            let mut line = String::new();
            let result = stdout.read_line(&mut line).map(|n| (n != 0).then_some(line));
            let stopped = !matches!(result, Ok(Some(_)));
            if reads.send(result).is_err() || stopped { break; }
        });
        Self { child, input: Some(input), output, io_threads: [Some(writer), Some(reader)], next_id: 1, status: None }
    }

    fn write(&self, bytes: Vec<u8>) -> std::io::Result<()> {
        let (done, result) = mpsc::channel();
        self.input.as_ref().unwrap().send((bytes, done)).expect("stdin writer");
        result.recv_timeout(WATCHDOG).expect("host stdin write deadline")
    }

    fn line(&self) -> Option<Value> {
        self.output.recv_timeout(WATCHDOG).expect("host response deadline").unwrap().map(|line| {
            assert!(line.ends_with('\n'));
            assert!(!line.ends_with("\r\n"), "host response must use LF");
            serde_json::from_str(&line).unwrap()
        })
    }

    fn raw(&self, text: &str) -> Value {
        self.write(text.as_bytes().to_vec()).unwrap();
        self.line().expect("a response to a terminated request")
    }

    fn call(&mut self, method: &str, params: Value) -> (u64, Value) {
        let id = self.next_id;
        self.next_id += 1;
        let request = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        (id, self.raw(&format!("{request}\n")))
    }

    fn success(&mut self, method: &str, params: Value, expected: Value) {
        let (id, response) = self.call(method, params);
        assert_result(response, id, expected);
    }

    fn error(&mut self, method: &str, params: Value, code: i32, message: &str) {
        let (id, response) = self.call(method, params);
        assert_error(response, json!(id), code, message);
    }

    fn hello(&mut self) {
        self.success("hello", json!({"version":1}), json!({"version":1,"mode":"synthetic"}));
    }

    fn open(&mut self, generation: u64, width: u32, height: u32, fps: u32, source: Value) {
        self.success("open", open_params(generation, width, height, fps, source), json!({"generation":generation}));
    }

    fn step(&mut self, now: u64, seq: u64) {
        self.success("step", json!({"now_ns":now}), json!({"seq":seq}));
    }

    fn wait(&mut self) -> ExitStatus {
        let deadline = Instant::now() + WATCHDOG;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                self.status = Some(status);
                return status;
            }
            assert!(Instant::now() < deadline, "host exit deadline");
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn shutdown(&mut self) {
        self.success("shutdown", json!({}), json!({}));
        assert!(self.line().is_none());
        assert!(self.wait().success());
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.input.take();
        if self.status.is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        for worker in self.io_threads.iter_mut().filter_map(Option::take) {
            let _ = worker.join();
        }
    }
}

fn assert_result(actual: Value, id: u64, expected: Value) {
    assert_eq!(actual, json!({"jsonrpc":"2.0","id":id,"result":expected}));
}

fn assert_error(actual: Value, id: Value, code: i32, message: &str) {
    assert_eq!(actual, json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}}));
}

fn https(url: &str) -> Value { json!({"kind":"https","url":url}) }

fn source() -> Value { https("https://example.org/overlay?q=v#f") }

fn open_params(generation: u64, width: u32, height: u32, fps: u32, source: Value) -> Value {
    json!({"generation":generation,"width":width,"height":height,"fps":fps,"source":source})
}

fn empty_session(session: &BrowserSessionDir) {
    assert!(fs::read_dir(session.path()).unwrap().next().is_none());
}

#[test]
fn synthetic_stdio_negotiates_v1_and_rejects_invalid_envelopes() {
    let root = TempRoot::new();
    let session = root.session();
    let mut host = Host::spawn(&session);

    for id in [2, 2_147_483_647] {
        let response = host.raw(&format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"hello\",\"params\":{{\"version\":1}}}}\n"));
        assert_error(response, json!(id), -32600, "invalid_request");
    }
    let oversize_id = host.raw("{\"jsonrpc\":\"2.0\",\"id\":2147483648,\"method\":\"hello\",\"params\":{\"version\":1}}\n");
    assert_eq!(oversize_id["error"], json!({"code":-32600,"message":"invalid_request"}));
    assert_result(host.raw("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"hello\",\"params\":{\"version\":1}}\r\n"),
        1, json!({"version":1,"mode":"synthetic"}));
    host.next_id = 2;
    assert_error(host.raw("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\",\"params\":{}}\n"),
        json!(1), -32600, "invalid_request");
    for bad in [
        "[{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\",\"params\":{}}]\n",
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"id\":2,\"method\":\"ping\",\"params\":{}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"hello\",\"params\":{\"version\":1,\"version\":1}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":2.0,\"method\":\"ping\",\"params\":{}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":\"PRIVATE-ID\",\"method\":\"ping\",\"params\":{}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":null,\"method\":\"ping\",\"params\":{}}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"ping\",\"params\":{}}\n",
    ] {
        assert_error(host.raw(bad), Value::Null, -32600, "invalid_request");
    }
    assert_error(host.raw("{bad-private-content}\n"), Value::Null, -32700, "parse_error");
    host.write(b"{\"private\":\"\xff\"}\n".to_vec()).unwrap();
    assert_error(host.line().unwrap(), Value::Null, -32700, "parse_error");

    host.error("step", json!({"now_ns":0}), -32003, "invalid_state");
    host.error("crash", json!({}), -32003, "invalid_state");
    host.error("private-unknown-method", json!({}), -32601, "method_not_found");
    host.error("hello", json!({"version":1}), -32003, "invalid_state");
    host.error("ping", json!({"private_unknown_key":"private-value"}), -32602, "invalid_params");
    host.error("step", json!({"now_ns":"private-params"}), -32602, "invalid_params");
    host.success("ping", json!({}), json!({}));

    for suffix in [",\"private_unknown_key\":\"secret\"", ""] {
        let version = if suffix.is_empty() { json!(2) } else { json!("2.0") };
        let id = host.next_id;
        assert_error(host.raw(&format!("{{\"jsonrpc\":{version},\"id\":{id},\"method\":\"ping\",\"params\":{{}}{suffix}}}\n")),
            json!(id), -32600, "invalid_request");
        host.success("ping", json!({}), json!({}));
    }

    let request = format!("{{\"jsonrpc\":\"2.0\",\"id\":{},\"method\":\"ping\",\"params\":{{}}}}", host.next_id);
    let exact = format!("{request}{}\n", " ".repeat(MAX_LINE - request.len() - 1));
    assert_eq!(exact.len(), MAX_LINE);
    assert_result(host.raw(&exact), host.next_id, json!({}));
    host.next_id += 1;
    host.shutdown();
    empty_session(&session);

    let before_hello = root.session();
    let mut host = Host::spawn(&before_hello);
    host.error("open", open_params(1,64,64,30,source()), -32003, "invalid_state");
    for method in ["ping", "shutdown"] {
        host.error(method, json!({}), -32003, "invalid_state");
    }
    for version in [json!(0), json!(2), json!("1"), json!(1.0)] {
        host.error("hello", json!({"version":version}), -32602, "invalid_params");
    }
    host.hello();
    host.open(1, 64, 64, 30, source());
    host.error("open", open_params(2,64,64,30,source()), -32003, "invalid_state");
    host.shutdown();
    empty_session(&before_hello);

    for terminated in [true, false] {
        let session = root.session();
        let mut host = Host::spawn(&session);
        host.hello();
        let prefix = r#"{"jsonrpc":"2.0","id":2,"method":"open","params":{"generation":1,"width":64,"height":64,"fps":30,"source":{"kind":"https","url":"https://example.org"}}}"#;
        let mut request = prefix.as_bytes().to_vec();
        if terminated {
            request.resize(MAX_LINE, b' ');
            request.push(b'\n');
        }
        if let Err(error) = host.write(request) {
            assert!(terminated && error.kind() == std::io::ErrorKind::BrokenPipe, "{error}");
        }
        host.input.take();
        assert!(host.line().is_none());
        host.wait();
        empty_session(&session);
    }
}

#[test]
fn synthetic_open_rechecks_source_policy_without_frames_on_denial() {
    let root = TempRoot::new();
    let session = root.session();
    let mut host = Host::spawn(&session);
    host.hello();
    let denied = [
        "", "HTTPS://example.org", "https://example.org:", "https://example.org:0443",
        "https://example.org:444", "http://public.example", "http://localhost", "https://LOCALHOST",
        "https://x.localhost", "https://x.local", "https://x.internal", "https://x.home.arpa",
        "https://example.org.", "https://exam%70le.org", "https://user:password@example.org/",
        "https://example.org\\a", "https:///a", "https://example", "https://-x.org",
        "https://x.123", "https://é.org", "https://127.0.0.1", "https://127.1",
        "https://2130706433", "https://0x7f000001", "https://0177.0.0.1",
        "https://[::1]", "https://[::ffff:127.0.0.1]",
        "https://ex\tample.org", "https://example.org/a b", "https://example.org/<x>",
        "https://example.org/\"x", "https://example.org/%00", "https://example.org/%7f",
        "https://example.org/%5C", "https://example.org/%G0",
        "file:///private.html", "javascript:alert(1)", "blob:https://example.org/a",
        "data:text/html,a", "about:blank", "ftp://example.org", "wss://example.org",
        "/private.html", "C:/private.html", "\\\\server\\share\\private.html",
    ];
    for url in denied {
        host.error("open", open_params(7, 64, 64, 30, https(url)), -32001, "policy_denied");
        empty_session(&session);
    }
    for (url, approved) in [
        ("http://localhost:8080", false), ("http://LOCALHOST:8080", true),
        ("http://Localhost:8080", true), ("http://localhost:", true), ("http://localhost:080", true),
        ("http://localhost:0", true), ("http://localhost:65536", true), ("http://127.0.0.1:8080", true),
        ("https://example.org", true),
    ] {
        host.error("open", open_params(7,64,64,30,json!({"kind":"localhost","url":url,"approved":approved})),
            -32001, "policy_denied");
        empty_session(&session);
    }
    host.error("open", open_params(7,64,64,30,json!({"kind":"localhost","url":"http://localhost:8080"})),
        -32001, "policy_denied");

    for html in [String::new(), "a\0b".into(), format!("{}x", "é".repeat(1_048_576 / 2))] {
        host.error("open", open_params(7,64,64,30,json!({"kind":"local_html","html":html})),
            -32602, "invalid_params");
        empty_session(&session);
    }
    for source in [
        json!({"kind":"local_html","html":false}),
        json!({"kind":"local_html","html":"ok","path":"private.html"}),
        json!({"kind":"https","url":"https://example.org","css":"private css"}),
    ] {
        host.error("open", open_params(7, 64, 64, 30, source), -32602, "invalid_params");
        empty_session(&session);
    }

    host.open(7, 64, 64, 30, source());
    empty_session(&session);
    host.step(0, 1);
    assert_eq!(frame(&session, 7, 64, 64, 0).unwrap().seq, 1);
    host.shutdown();

    for source in [
        json!({"kind":"localhost","url":"http://localhost:8080/a","approved":true}),
        json!({"kind":"local_html","html":"<p>日本語</p>"}),
        json!({"kind":"local_html","html":"x"}),
        json!({"kind":"local_html","html":"é".repeat(1_048_576 / 2)}),
    ] {
        let session = root.session();
        let mut host = Host::spawn(&session);
        host.hello();
        host.open(1, 64, 64, 30, source);
        empty_session(&session);
        host.step(0, 1);
        assert_eq!(frame(&session, 1, 64, 64, 0).unwrap().seq, 1);
        host.shutdown();
    }
}

fn frame(session: &BrowserSessionDir, generation: u64, width: u32, height: u32, last_seq: u64) -> Option<BrowserFrame> {
    read_browser_frame(session.path(), generation, width, height, last_seq).unwrap()
}

fn header(generation: u64, seq: u64, width: u32, height: u32) -> Vec<u8> {
    let mut bytes = b"FSBR".to_vec();
    bytes.extend(1_u16.to_le_bytes());
    bytes.extend(48_u16.to_le_bytes());
    bytes.extend(generation.to_le_bytes());
    bytes.extend(seq.to_le_bytes());
    bytes.extend(width.to_le_bytes());
    bytes.extend(height.to_le_bytes());
    bytes.extend((width * 4).to_le_bytes());
    bytes.extend(1_u32.to_le_bytes());
    bytes.extend((u64::from(width) * u64::from(height) * 4).to_le_bytes());
    assert_eq!(bytes.len(), 48);
    bytes
}

fn slot(session: &BrowserSessionDir, index: u32) -> PathBuf {
    session.path().join(format!("slot-{index}.fsbr"))
}

#[test]
fn synthetic_frame_ring_has_exact_rgba_bytes_and_wraps() {
    let root = TempRoot::new();
    let session = root.session();
    let mut host = Host::spawn(&session);
    host.hello();
    host.open(7, 64, 64, 30, source());
    empty_session(&session);
    host.step(0, 1);

    let bytes = fs::read(slot(&session, 0)).unwrap();
    assert_eq!(bytes.len(), 48 + 16_384);
    assert_eq!(&bytes[..48], header(7, 1, 64, 64));
    assert_eq!(&bytes[48..52], &[1, 7, 17, 255]);
    assert_eq!(&bytes[bytes.len()-4..], &[64, 70, 143, 255]);
    let expected: Vec<u8> = (0..64_u8).flat_map(|y| (0..64_u8).flat_map(move |x| [x+1,y+7,x+y+17,255])).collect();
    let first = frame(&session, 7, 64, 64, 0).unwrap();
    assert_eq!((first.generation, first.seq, first.width, first.height), (7, 1, 64, 64));
    assert_eq!(first.rgba, expected);
    assert_eq!(&bytes[48..], first.rgba);
    let mut old = fs::File::open(slot(&session, 0)).unwrap();
    for seq in 2..=5 { host.step((seq-1)*PERIOD_30, seq); }
    for (index, seq) in [4,5,3].into_iter().enumerate() {
        assert_eq!(&fs::read(slot(&session, index as u32)).unwrap()[..48], header(7, seq, 64, 64));
    }
    let mut old_bytes = Vec::new();
    std::io::Read::read_to_end(&mut old, &mut old_bytes).unwrap();
    drop(old);
    assert_eq!(old_bytes, bytes, "an open reader must retain the committed bytes");
    assert_eq!(frame(&session, 7, 64, 64, 4).unwrap().seq, 5);
    assert!(frame(&session, 7, 64, 64, 5).is_none());
    assert!(frame(&session, 8, 64, 64, 0).is_none());
    host.shutdown();
}

#[test]
fn synthetic_resolution_and_rate_limits_hold_at_boundaries() {
    let root = TempRoot::new();
    let session = root.session();
    let mut host = Host::spawn(&session);
    host.hello();
    host.open(MAX_SAFE_INTEGER, 3840, 3840, 60, source());
    host.step(0, 1);
    let bytes = fs::read(slot(&session, 0)).unwrap();
    assert_eq!(bytes.len(), 58_982_448);
    assert_eq!(&bytes[..48], header(MAX_SAFE_INTEGER, 1, 3840, 3840));
    assert_eq!(&bytes[bytes.len()-4..], &[0, 254, 15, 255]);
    assert!(bytes[51..].iter().step_by(4).all(|alpha| *alpha == 255));
    host.shutdown();

    let session = root.session();
    let mut host = Host::spawn(&session);
    host.hello();
    for (width,height,fps) in [(63,64,30),(3841,64,30),(64,63,30),(64,3841,30),(64,64,0),(64,64,61)] {
        host.error("open", open_params(1,width,height,fps,source()), -32602, "invalid_params");
        empty_session(&session);
    }
    for generation in [json!(0), json!(MAX_SAFE_INTEGER+1), json!(1.0), json!("1")] {
        let mut params = open_params(1,64,64,30,source());
        params["generation"] = generation;
        host.error("open", params, -32602, "invalid_params");
        empty_session(&session);
    }
    for key in ["width", "height", "fps"] {
        let mut params = open_params(1,64,64,30,source());
        params[key] = json!(64.0);
        host.error("open", params, -32602, "invalid_params");
        empty_session(&session);
    }
    host.open(1, 64, 64, 60, source());
    for (time, seq) in [(0,1),(16_666_666,1),(16_666_667,2),(1_000_000_000,3),(1_000_000_000,3)] {
        host.step(time, seq);
        assert_eq!(frame(&session, 1, 64, 64, 0).unwrap().seq, seq);
    }
    host.shutdown();

    let session = root.session();
    let mut host = Host::spawn(&session);
    host.hello();
    host.open(2, 64, 64, 1, source());
    host.step(0, 1);
    host.step(999_999_999, 1);
    host.step(1_000_000_000, 2);
    for time in [json!(999_999_999), json!(-1), json!(1.0), json!(MAX_SAFE_INTEGER+1)] {
        host.error("step", json!({"now_ns":time}), -32602, "invalid_params");
        assert_eq!(frame(&session, 2, 64, 64, 0).unwrap().seq, 2);
    }
    host.step(MAX_SAFE_INTEGER, 3);
    host.step(MAX_SAFE_INTEGER, 3);
    host.shutdown();
}

fn write_slot(path: &Path, bytes: &[u8]) {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path).unwrap().write_all(bytes).unwrap();
}

fn commit(seq: u64) -> Vec<u8> {
    let mut bytes = header(7, seq, 64, 64);
    bytes.extend([9, 17, 29, 255].repeat(64*64));
    bytes
}

fn assert_ring_error(path: &Path) {
    let result: Result<Option<BrowserFrame>, BrowserHostError> = read_browser_frame(path, 7, 64, 64, 0);
    let error = result.err().expect("unsafe directory or slot must fail closed");
    for output in [error.to_string(), format!("{error:?}")] {
        assert!(!output.contains("slot-"));
        assert!(!output.contains("flat-browser-s7-"));
        assert!(!output.contains("private-ring-target"));
    }
}

#[cfg(unix)]
fn check_platform_ring_permissions(root: &TempRoot, outside: &Path) {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let session = root.session();
    let path = slot(&session, 0);
    write_slot(&path, &commit(1));
    assert_eq!(fs::metadata(session.path()).unwrap().permissions().mode() & 0o777, 0o700);
    fs::set_permissions(session.path(), fs::Permissions::from_mode(0o755)).unwrap();
    assert_ring_error(session.path());
    fs::set_permissions(session.path(), fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert_ring_error(session.path());
    fs::remove_file(&path).unwrap();
    symlink(outside, &path).unwrap();
    assert_ring_error(session.path());
    drop(session);
    assert_eq!(fs::read(outside).unwrap(), commit(1));

    let session = root.session();
    let alias = root.0.join("private-ring-target-dir");
    symlink(session.path(), &alias).unwrap();
    assert_ring_error(&alias);
}

#[cfg(windows)]
fn check_platform_ring_permissions(root: &TempRoot, outside: &Path) {
    use std::os::windows::fs::{symlink_dir, symlink_file};

    let grant_others_read = |path: &Path| {
        let result = Command::new("icacls").arg(path).args(["/grant", "*S-1-1-0:(R)"]).output().unwrap();
        assert!(result.status.success(), "{:?}", result);
    };

    let session = root.session();
    grant_others_read(session.path());
    assert_ring_error(session.path());
    drop(session);

    let session = root.session();
    let path = slot(&session, 0);
    write_slot(&path, &commit(1));
    grant_others_read(&path);
    assert_ring_error(session.path());
    fs::remove_file(&path).unwrap();

    let alias = root.0.join("private-ring-target-dir");
    for result in [symlink_file(outside, &path), symlink_dir(session.path(), &alias)] {
        if let Err(error) = result {
            // Windows may withhold SeCreateSymbolicLinkPrivilege. Hard links
            // and both DACL checks above are still exercised on this host.
            assert_eq!(error.raw_os_error(), Some(1314));
        }
    }
    for (link, ring) in [(&path, session.path()), (&alias, alias.as_path())] {
        if fs::symlink_metadata(link).is_ok() {
            assert_ring_error(ring);
        }
    }
    if fs::symlink_metadata(&alias).is_ok() {
        fs::remove_dir(&alias).unwrap();
    }
    drop(session);
    assert_eq!(fs::read(outside).unwrap(), commit(1));
}

#[test]
fn ring_reader_ignores_bad_slots_and_never_publishes_torn_or_foreign_frames() {
    type ReadBrowserFrame = fn(&Path, u64, u32, u32, u64) -> Result<Option<BrowserFrame>, BrowserHostError>;
    let _: ReadBrowserFrame = read_browser_frame;
    let root = TempRoot::new();
    let session = root.session();
    write_slot(&slot(&session, 0), &commit(1));
    for (label, offset, value) in [
        ("magic",0,&b"BAD!"[..]), ("version",4,&2_u16.to_le_bytes()),
        ("header size",6,&47_u16.to_le_bytes()), ("generation",8,&8_u64.to_le_bytes()),
        ("zero sequence",16,&0_u64.to_le_bytes()), ("wrong slot",16,&3_u64.to_le_bytes()),
        ("sequence above limit",16,&(MAX_SAFE_INTEGER+2).to_le_bytes()),
        ("width",24,&65_u32.to_le_bytes()), ("height",28,&65_u32.to_le_bytes()),
        ("stride",32,&255_u32.to_le_bytes()), ("format",36,&2_u32.to_le_bytes()),
        ("huge payload",40,&u64::MAX.to_le_bytes()), ("alpha",51,&[254_u8]),
    ] {
        let mut bad = commit(2);
        bad[offset..offset+value.len()].copy_from_slice(value);
        write_slot(&slot(&session, 1), &bad);
        assert_eq!(frame(&session, 7, 64, 64, 0).unwrap().seq, 1, "{label}");
        assert!(frame(&session, 7, 64, 64, 1).is_none(), "{label}");
    }
    let valid = commit(2);
    for bad in [&valid[..47], &valid[..valid.len()-1], &[valid.as_slice(), &[0]].concat()] {
        write_slot(&slot(&session, 1), bad);
        assert_eq!(frame(&session, 7, 64, 64, 0).unwrap().seq, 1);
        assert!(frame(&session, 7, 64, 64, 1).is_none());
    }
    fs::remove_file(slot(&session, 1)).unwrap();
    write_slot(&slot(&session, 0), &commit(MAX_SAFE_INTEGER));
    assert_eq!(frame(&session, 7, 64, 64, 1).unwrap().seq, MAX_SAFE_INTEGER);

    let session = root.session();
    write_slot(&session.path().join("slot-0.tmp"), &commit(1));
    assert!(frame(&session, 7, 64, 64, 0).is_none());

    let outside = root.0.join("private-ring-target.fsbr");
    write_slot(&outside, &commit(1));
    let session = root.session();
    fs::hard_link(&outside, slot(&session, 0)).unwrap();
    assert_ring_error(session.path());
    drop(session);
    assert_eq!(fs::read(&outside).unwrap(), commit(1));

    let session = root.session();
    fs::create_dir(slot(&session, 0)).unwrap();
    assert_ring_error(session.path());
    check_platform_ring_permissions(&root, &outside);
}

#[test]
fn synthetic_resize_and_refresh_open_fresh_generations() {
    let root = TempRoot::new();
    let sessions = [root.session(), root.session(), root.session()];
    for (index, (generation, width)) in [(5,64),(6,64),(7,128)].into_iter().enumerate() {
        let session = &sessions[index];
        for older in &sessions[..index] {
            assert_ne!(session.path(), older.path());
        }
        let mut host = Host::spawn(session);
        host.hello();
        host.open(generation, width, 64, 30, source());
        assert!(frame(session, generation, width, 64, 0).is_none());
        host.step(0, 1);
        let latest = frame(session, generation, width, 64, 0).unwrap();
        assert_eq!((latest.generation, latest.seq, latest.width, latest.height), (generation, 1, width, 64));
        assert_eq!(&latest.rgba[..4], &[1, generation as u8, 17, 255]);
        assert!(frame(session, generation-1, width, 64, 0).is_none());
        if index > 0 {
            assert!(frame(&sessions[index-1], generation, 64, 64, 0).is_none());
        }
        host.shutdown();
    }
}

#[test]
fn synthetic_crash_and_eof_are_reaped_and_ring_is_cleaned() {
    let root = TempRoot::new();
    let keep = root.session();
    write_slot(&slot(&keep, 0), &commit(1));
    for crashed in [true, false] {
        let session = root.session();
        let path = session.path().to_owned();
        let mut host = Host::spawn(&session);
        host.hello();
        host.open(7, 64, 64, 30, source());
        host.step(0, 1);
        assert!(slot(&session, 0).is_file());
        if crashed {
            let id = host.next_id;
            host.write(format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"crash\",\"params\":{{}}}}\n").into_bytes()).unwrap();
        } else {
            host.input.take();
        }
        assert!(host.line().is_none());
        assert_eq!(host.wait().success(), !crashed);
        drop(host);
        write_slot(&path.join("slot-2.tmp"), &commit(3));
        assert!(path.join("slot-2.tmp").is_file());
        drop(session);
        assert!(!path.exists());
        assert_eq!(fs::read(slot(&keep, 0)).unwrap(), commit(1));
    }
}
