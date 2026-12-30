//! R3 S7 Phase 5A-1 transport acceptance, using literal wire fixtures and Cargo's helper.

use flat_capture::texture_share::{
    game_capture_helper_command, GameCaptureReceiver, GameCaptureSessionDir, TextureReceiver,
    TextureShareError, TextureShareNativeBackend,
};
use flat_capture::{
    HybridCaptureSource, HybridState, NativeCaptureConfig, NativeCaptureTarget, NativePixelFormat,
    VideoSource, NATIVE_STOP_TIMEOUT,
};
use flat_core::game_capture::{
    decode_game_capture_frame_header, decode_game_capture_helper_request,
    decode_game_capture_reply, decode_game_capture_request, encode_game_capture_frame_header,
    encode_game_capture_reply, encode_game_capture_request, GameCaptureFrameError,
    GameCaptureFrameHeader, GameCaptureHelperPhase, GameCaptureHelperTarget, GameCaptureRpcCall,
    GameCaptureRpcError, GameCaptureRpcFault, GameCaptureRpcReply, GameCaptureRpcRequest,
    GameCaptureRpcResult, GamePixelFormat, GAME_CAPTURE_FLAG_CPU_PAYLOAD,
    GAME_CAPTURE_FLAG_DX11_HANDLE, GAME_CAPTURE_FRAME_HEADER_BYTES, GAME_CAPTURE_MAX_PAYLOAD_BYTES,
    GAME_CAPTURE_MAX_RPC_ID, GAME_CAPTURE_RING_SLOTS, GAME_CAPTURE_RPC_MAX_DEPTH,
    GAME_CAPTURE_RPC_MAX_LINE_BYTES, GAME_CAPTURE_WIRE_VERSION,
};
use flat_core::GameCaptureMode;
use serde_json::{json, Value};
use std::{
    fs::{self, OpenOptions},
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin},
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant},
};

const WAIT: Duration = Duration::from_secs(5);
const HELLO: &str = r#"{"jsonrpc":"2.0","id":1,"method":"Hello","params":{"protocolVersion":1}}"#;

fn record(payload: &str) -> Vec<u8> {
    [payload.as_bytes(), b"\n"].concat()
}

fn wire_request(id: u32, method: &str, params: Value) -> Vec<u8> {
    record(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}).to_string())
}

fn wire_result(id: u32, result: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":result})
}

fn wire_error(id: Option<u32>, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

fn hello_result(synthetic: bool) -> Value {
    json!({"protocolVersion":1,"transport":"file_ring_v1","slotCount":3,"synthetic":synthetic})
}

fn assert_record(bytes: &[u8], expected: &Value) {
    assert_eq!(bytes.last(), Some(&b'\n'));
    let payload = &bytes[..bytes.len() - 1];
    assert!(!payload.contains(&b'\n') && !payload.contains(&b'\r'));
    let value: Value = serde_json::from_slice(payload).unwrap();
    assert_eq!(&value, expected);
    // Value serialization sorts keys, so compare length to check compactness independently of order.
    assert_eq!(payload.len(), value.to_string().len());
}

#[test]
fn rpc_enum_strings_and_result_shapes_are_exact() {
    use GameCaptureRpcCall as Call;
    use GameCaptureRpcError as Error;
    use GameCaptureRpcResult as ResultKind;

    assert_eq!(GameCaptureMode::default(), GameCaptureMode::Auto);
    assert_eq!(serde_json::to_value(GameCaptureMode::Auto).unwrap(), "auto");
    assert_eq!(
        serde_json::from_value::<GameCaptureMode>(json!("auto")).unwrap(),
        GameCaptureMode::Auto
    );
    for invalid in [json!("Auto"), json!("AUTO"), json!("manual"), Value::Null] {
        assert!(serde_json::from_value::<GameCaptureMode>(invalid).is_err());
    }
    for (format, name) in [
        (GamePixelFormat::Rgba8, "rgba8"),
        (GamePixelFormat::Bgra8, "bgra8"),
    ] {
        assert_eq!(serde_json::to_value(format).unwrap(), name);
        assert_eq!(
            serde_json::from_value::<GamePixelFormat>(json!(name)).unwrap(),
            format
        );
    }
    for invalid in [json!("Rgba8"), json!("Bgra8"), json!("rgba"), Value::Null] {
        assert!(serde_json::from_value::<GamePixelFormat>(invalid).is_err());
    }

    let hello = GameCaptureRpcRequest {
        id: 1,
        call: Call::Hello {
            protocol_version: 1,
        },
    };
    assert_eq!(
        decode_game_capture_request(&record(HELLO)),
        Ok(hello.clone())
    );
    assert_record(
        &encode_game_capture_request(&hello).unwrap(),
        &serde_json::from_str(HELLO).unwrap(),
    );
    for (call, body, result) in [
        (
            hello.call.clone(),
            hello_result(true),
            ResultKind::Hello { synthetic: true },
        ),
        (
            Call::Status,
            json!({"phase":"ready","frameSeq":0}),
            ResultKind::Status {
                phase: GameCaptureHelperPhase::Ready,
                frame_seq: 0,
            },
        ),
        (
            Call::Status,
            json!({"phase":"attached","frameSeq":18446744073709551615_u64}),
            ResultKind::Status {
                phase: GameCaptureHelperPhase::Attached,
                frame_seq: u64::MAX,
            },
        ),
        (
            Call::AttachTarget {
                target: GameCaptureHelperTarget::Synthetic,
            },
            json!({}),
            ResultKind::AttachTarget,
        ),
        (
            Call::PublishSyntheticFrame {
                width: 2,
                height: 2,
                pixel_format: GamePixelFormat::Bgra8,
            },
            json!({"frameSeq":1}),
            ResultKind::PublishSyntheticFrame { frame_seq: 1 },
        ),
        (Call::Detach, json!({}), ResultKind::Detach),
        (Call::Shutdown, json!({}), ResultKind::Shutdown),
    ] {
        let request = GameCaptureRpcRequest { id: 1, call };
        let reply = GameCaptureRpcReply {
            id: Some(1),
            result: Ok(result),
        };
        let wire = wire_result(1, body);
        assert_record(&encode_game_capture_reply(&reply).unwrap(), &wire);
        assert_eq!(
            decode_game_capture_reply(&record(&wire.to_string()), &request),
            Ok(reply)
        );
    }

    for (error, code, message) in [
        (Error::ParseError, -32700, "PARSE_ERROR"),
        (Error::InvalidRequest, -32600, "INVALID_REQUEST"),
        (Error::MethodNotFound, -32601, "METHOD_NOT_FOUND"),
        (Error::InvalidParams, -32602, "INVALID_PARAMS"),
        (Error::InvalidState, -32001, "INVALID_STATE"),
        (Error::UnsignedHook, -32002, "UNSIGNED_HOOK"),
        (Error::Transport, -32003, "TRANSPORT_ERROR"),
        (Error::UnsupportedVersion, -32004, "UNSUPPORTED_VERSION"),
    ] {
        for id in [Some(1), None] {
            if id.is_none() && !matches!(error, Error::ParseError | Error::InvalidRequest) {
                continue;
            }
            let wire = wire_error(id, code, message);
            let reply = GameCaptureRpcReply {
                id,
                result: Err(error),
            };
            assert_record(&encode_game_capture_reply(&reply).unwrap(), &wire);
            assert_eq!(
                decode_game_capture_reply(&record(&wire.to_string()), &hello),
                Ok(reply)
            );
        }
    }

    let deep = format!(
        r#"{{"jsonrpc":"2.0","id":1,"result":{{"extra":{}0{}}}}}"#,
        "[".repeat(15),
        "]".repeat(15)
    );
    for raw in [
        deep.as_str(),
        r#"{"jsonrpc":"2.0","id":1,"result":{"x":1,"\u0078":2}}"#,
        r#"[]"#,
        r#"{"jsonrpc":"1.0","id":1,"result":{}}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":{},"extra":0}"#,
        r#"{"jsonrpc":"2.0","id":1}"#,
        r#"{"jsonrpc":"2.0","result":{}}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":{},"error":{}}"#,
        r#"{"jsonrpc":"2.0","id":null,"result":{}}"#,
        r#"{"jsonrpc":"2.0","id":1e0,"result":{}}"#,
        r#"{"jsonrpc":"2.0","id":2147483648,"result":{}}"#,
    ] {
        assert_eq!(
            decode_game_capture_reply(&record(raw), &hello)
                .unwrap_err()
                .error,
            Error::InvalidRequest,
            "{raw}",
        );
    }

    for wire in [
        wire_result(2, hello_result(true)),
        wire_error(None, -32602, "INVALID_PARAMS"),
        wire_error(Some(1), -32602, "PARSE_ERROR"),
        wire_error(Some(1), -1, "UNRECOGNIZED"),
        json!({"jsonrpc":"2.0","id":1,"error":{"code":-32602,"message":"INVALID_PARAMS","data":"x"}}),
        json!({"jsonrpc":"2.0","id":1,"error":{"code":"-32602","message":"INVALID_PARAMS"}}),
        wire_result(
            1,
            json!({"protocolVersion":1,"transport":"file_ring_v1","slotCount":3}),
        ),
        wire_result(
            1,
            json!({"protocolVersion":1,"transport":"file_ring_v1","slotCount":3,"synthetic":1}),
        ),
        wire_result(
            1,
            json!({"protocolVersion":1,"transport":"file_ring_v1","slotCount":3,"synthetic":true,"extra":0}),
        ),
        wire_result(
            1,
            json!({"protocolVersion":2,"transport":"file_ring_v1","slotCount":3,"synthetic":true}),
        ),
        wire_result(
            1,
            json!({"protocolVersion":1,"transport":"FileRingV1","slotCount":3,"synthetic":true}),
        ),
        wire_result(
            1,
            json!({"protocolVersion":1,"transport":"file_ring_v1","slotCount":4,"synthetic":true}),
        ),
    ] {
        assert_eq!(
            decode_game_capture_reply(&record(&wire.to_string()), &hello)
                .unwrap_err()
                .error,
            Error::Transport,
            "{wire}",
        );
    }
    for (call, invalid) in [
        (Call::Status, json!({"phase":"ready","frameSeq":1})),
        (Call::Status, json!({"phase":"Attached","frameSeq":0})),
        (Call::Status, json!({"phase":"attached","frameSeq":"1"})),
        (
            Call::PublishSyntheticFrame {
                width: 2,
                height: 2,
                pixel_format: GamePixelFormat::Rgba8,
            },
            json!({"frameSeq":0}),
        ),
        (Call::Shutdown, json!({"extra":true})),
    ] {
        let request = GameCaptureRpcRequest { id: 1, call };
        assert_eq!(
            decode_game_capture_reply(&record(&wire_result(1, invalid).to_string()), &request)
                .unwrap_err()
                .error,
            Error::Transport,
        );
    }
}

fn request_fault(bytes: &[u8], id: Option<u32>, error: GameCaptureRpcError) {
    assert_eq!(
        decode_game_capture_request(bytes),
        Err(GameCaptureRpcFault { id, error }),
        "{bytes:?}"
    );
}

#[test]
fn rpc_line_depth_duplicate_and_validation_order() {
    use GameCaptureRpcError as Error;
    const CAP: usize = 16_384;
    assert_eq!(GAME_CAPTURE_RPC_MAX_LINE_BYTES, CAP);
    assert_eq!(GAME_CAPTURE_RPC_MAX_DEPTH, 16);
    assert_eq!(GAME_CAPTURE_MAX_RPC_ID, 2_147_483_647);

    for size in [CAP - 1, CAP] {
        let payload = HELLO.to_owned() + &" ".repeat(size - HELLO.len());
        assert_eq!(
            decode_game_capture_request(&record(&payload)).unwrap().id,
            1
        );
        assert_eq!(
            decode_game_capture_request(&record(&(payload + "\r")))
                .unwrap()
                .id,
            1
        );
    }
    let oversized = HELLO.to_owned() + &" ".repeat(CAP + 1 - HELLO.len());
    request_fault(&record(&oversized), None, Error::ParseError);
    for bytes in [
        &b"\xff\n"[..],
        b"\n",
        b" \t\r\n",
        b"{}\r",
        b"{}\n{}\n",
        b"{\r}\n",
        b"\xef\xbb\xbf{}\n",
        HELLO.as_bytes(),
    ] {
        request_fault(bytes, None, Error::ParseError);
    }

    for raw in [
        r#"{"jsonrpc":"2.1","id":1,"method":"Status","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":1,"params":{}}"#,
        r#"[{"jsonrpc":"2.0","id":1,"method":"Status","params":{}}]"#,
        r#"{"jsonrpc":"2.0","method":"Status","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"Status"}"#,
        r#"{"jsonrpc":"2.0","id":1,"params":{}}"#,
        r#"{"id":1,"method":"Status","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"Status","params":{},"extra":0}"#,
        r#"{"jsonrpc":"2.0","id":null,"method":"Status","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":"1","method":"Status","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":1e0,"method":"Status","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":1.0,"method":"Status","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":0,"method":"Status","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":-1,"method":"Status","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":2147483648,"method":"Status","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":1,"\u0069d":2,"method":"Status","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"Status","params":{"nested":{"a":1,"\u0061":2}}}"#,
    ] {
        request_fault(&record(raw), None, Error::InvalidRequest);
    }
    assert_eq!(
        decode_game_capture_request(&wire_request(2_147_483_647, "Status", json!({})))
            .unwrap()
            .id,
        2_147_483_647,
    );
    for invalid in [
        Value::Null,
        json!([]),
        json!({"s":r#"[{\"]}}[[[[[[[[[[[[[[[[[["#}),
    ] {
        request_fault(
            &wire_request(1, "Status", invalid),
            Some(1),
            Error::InvalidParams,
        );
    }
    for raw in [
        r#"{"jsonrpc":"2.0","id":1,"method":"Status","params":{"n":1e400}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"Status","params":{"n":"\ud800"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"Status","params":{"a":0,"a":1,"z":tru}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"Status","params":{"a":0,"a":1,"z":1e400}}"#,
        r#"}{"#,
    ] {
        request_fault(&record(raw), None, Error::ParseError);
    }
    let nested = |arrays: usize, value: &str| -> Vec<u8> {
        record(&format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"Status","params":{{"extra":{}{value}{}}}}}"#,
            "[".repeat(arrays),
            "]".repeat(arrays)
        ))
    };
    let ready = Some(GameCaptureHelperPhase::Ready);
    let depth_case = |bytes: &[u8], id: Option<u32>, error: GameCaptureRpcError| {
        request_fault(bytes, id, error);
        assert_eq!(
            decode_game_capture_helper_request(bytes, 1, ready),
            Err(GameCaptureRpcFault { id, error }),
        );
    };
    depth_case(&nested(14, "0"), Some(2), Error::InvalidParams);
    depth_case(&nested(15, "0"), None, Error::InvalidRequest);
    depth_case(&nested(15, "not_json"), None, Error::InvalidRequest);
    for selector in [
        "wgc:window:0x0",
        "wgc:window:0x01",
        "wgc:window:0xA",
        "wgc:window:0X1a",
        "wgc:window:0x123456789",
        "wgc:display:primary",
        "wgc:window:0x1a ",
    ] {
        request_fault(
            &wire_request(
                2,
                "AttachTarget",
                json!({"target":"window","sourceSpec":selector}),
            ),
            Some(2),
            Error::InvalidParams,
        );
    }
    for (method, params) in [
        ("Hello", json!({"protocolVersion":65536})),
        ("Hello", json!({"protocolVersion":1.0})),
        (
            "AttachTarget",
            json!({"target":"synthetic","sourceSpec":"wgc:window:0x1a"}),
        ),
        (
            "PublishSyntheticFrame",
            json!({"width":0,"height":2,"pixelFormat":"rgba8"}),
        ),
        (
            "PublishSyntheticFrame",
            json!({"width":2,"height":2,"pixelFormat":"Bgra8"}),
        ),
    ] {
        request_fault(
            &wire_request(2, method, params),
            Some(2),
            Error::InvalidParams,
        );
    }
}

struct Root(PathBuf);

impl Root {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let parent = fs::canonicalize(std::env::temp_dir()).unwrap();
        loop {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!("flat-game-capture-s7-{}-{n}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("could not create test root: {error}"),
            }
        }
    }

    fn session(&self) -> GameCaptureSessionDir {
        GameCaptureSessionDir::create(&self.0).unwrap()
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Helper {
    child: Child,
    input: Option<ChildStdin>,
    replies: Receiver<io::Result<Vec<u8>>>,
}

impl Helper {
    fn spawn(session: &GameCaptureSessionDir, synthetic: bool) -> Self {
        let executable = Path::new(env!("CARGO_BIN_EXE_flat_game_capture_helper"));
        let mut command = game_capture_helper_command(executable, session, synthetic).unwrap();
        assert_eq!(command.get_program(), executable.as_os_str());
        let mut args = vec![
            std::ffi::OsStr::new("--stdio"),
            std::ffi::OsStr::new("--session-dir"),
            session.path().as_os_str(),
        ];
        if synthetic {
            args.push(std::ffi::OsStr::new("--synthetic"));
        }
        assert_eq!(command.get_args().collect::<Vec<_>>(), args);
        let mut child = command.spawn().unwrap();
        let (tx, replies) = mpsc::sync_channel(2);
        let input = child.stdin.take();
        let output = child.stdout.take();
        let helper = Self {
            child,
            input,
            replies,
        };
        let mut output = BufReader::new(output.expect("piped stdout"));
        thread::spawn(move || loop {
            let mut line = Vec::new();
            match output.read_until(b'\n', &mut line) {
                Ok(0) => break,
                Ok(_) if tx.send(Ok(std::mem::take(&mut line))).is_ok() => {}
                Ok(_) => break,
                Err(error) => {
                    let _ = tx.send(Err(error));
                    break;
                }
            }
        });
        helper
    }

    fn send(&mut self, bytes: &[u8]) {
        let input = self.input.as_mut().expect("piped stdin");
        input.write_all(bytes).unwrap();
        input.flush().unwrap();
    }

    fn reply(&self, expected: &Value) {
        let line = self
            .replies
            .recv_timeout(WAIT)
            .expect("helper reply")
            .unwrap();
        assert_record(&line, expected);
    }

    fn call(&mut self, id: u32, method: &str, params: Value, expected: &Value) {
        self.send(&wire_request(id, method, params));
        self.reply(expected);
    }

    fn hello(&mut self, id: u32, synthetic: bool) {
        self.call(
            id,
            "Hello",
            json!({"protocolVersion":1}),
            &wire_result(id, hello_result(synthetic)),
        );
    }

    fn finish(&mut self, code: i32) {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert_eq!(status.code(), Some(code));
                break;
            }
            assert!(Instant::now() < deadline, "helper did not exit");
            thread::sleep(Duration::from_millis(5));
        }
        assert!(matches!(
            self.replies.recv_timeout(WAIT),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));
    }

    fn shutdown(&mut self, id: u32) {
        self.call(id, "Shutdown", json!({}), &wire_result(id, json!({})));
        self.finish(0);
    }

    fn attach(&mut self, id: u32) {
        self.call(
            id,
            "AttachTarget",
            json!({"target":"synthetic"}),
            &wire_result(id, json!({})),
        );
    }

    fn publish(&mut self, id: u32, format: &str, seq: u64) {
        self.call(
            id,
            "PublishSyntheticFrame",
            json!({"width":2,"height":2,"pixelFormat":format}),
            &wire_result(id, json!({"frameSeq":seq})),
        );
    }

    fn status(&mut self, id: u32, phase: &str, seq: u64) {
        self.call(
            id,
            "Status",
            json!({}),
            &wire_result(id, json!({"phase":phase,"frameSeq":seq})),
        );
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        self.input.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn rpc_handshake_phase_and_unsigned_attach_are_enforced() {
    let root = Root::new();
    let window = json!({"target":"window","sourceSpec":"wgc:window:0x1a"});

    for (method, params, code, message) in [
        ("Status", json!({}), -32600, "INVALID_REQUEST"),
        ("Unknown", Value::Null, -32600, "INVALID_REQUEST"),
        (
            "Hello",
            json!({"protocolVersion":0}),
            -32004,
            "UNSUPPORTED_VERSION",
        ),
        (
            "Hello",
            json!({"protocolVersion":2}),
            -32004,
            "UNSUPPORTED_VERSION",
        ),
    ] {
        let session = root.session();
        let mut helper = Helper::spawn(&session, true);
        helper.call(1, method, params, &wire_error(Some(1), code, message));
        helper.finish(1);
    }
    for (id, method) in [(2, "Status"), (1, "Status"), (3, "Hello")] {
        let session = root.session();
        let mut helper = Helper::spawn(&session, true);
        helper.hello(2, true);
        helper.call(
            id,
            method,
            Value::Null,
            &wire_error(Some(id), -32600, "INVALID_REQUEST"),
        );
        helper.finish(1);
    }
    {
        let session = root.session();
        let mut helper = Helper::spawn(&session, true);
        helper.call(
            1,
            "Hello",
            Value::Null,
            &wire_error(Some(1), -32602, "INVALID_PARAMS"),
        );
        helper.call(
            1,
            "Hello",
            json!({"protocolVersion":1}),
            &wire_error(Some(1), -32600, "INVALID_REQUEST"),
        );
        helper.finish(1);
    }
    {
        let session = root.session();
        let mut helper = Helper::spawn(&session, true);
        helper.send(HELLO.as_bytes());
        helper.input.take();
        helper.reply(&wire_error(None, -32700, "PARSE_ERROR"));
        helper.finish(1);
    }
    {
        let session = root.session();
        let mut helper = Helper::spawn(&session, false);
        helper.hello(1, false);
        helper.call(
            2,
            "AttachTarget",
            window.clone(),
            &wire_error(Some(2), -32002, "UNSIGNED_HOOK"),
        );
        helper.call(
            3,
            "AttachTarget",
            json!({"target":"synthetic"}),
            &wire_error(Some(3), -32602, "INVALID_PARAMS"),
        );
        helper.status(4, "ready", 0);
        assert_eq!(fs::read_dir(session.path()).unwrap().count(), 0);
        helper.shutdown(5);
    }
    {
        let session = root.session();
        let mut helper = Helper::spawn(&session, true);
        helper.call(
            1,
            "Hello",
            json!({"protocolVersion":"1"}),
            &wire_error(Some(1), -32602, "INVALID_PARAMS"),
        );
        helper.hello(2, true);
        helper.call(
            3,
            "PublishSyntheticFrame",
            Value::Null,
            &wire_error(Some(3), -32001, "INVALID_STATE"),
        );
        helper.call(
            4,
            "Unknown",
            Value::Null,
            &wire_error(Some(4), -32601, "METHOD_NOT_FOUND"),
        );
        helper.call(
            5,
            "AttachTarget",
            window,
            &wire_error(Some(5), -32602, "INVALID_PARAMS"),
        );
        helper.attach(6);
        helper.status(7, "attached", 0);
        helper.call(
            8,
            "AttachTarget",
            Value::Null,
            &wire_error(Some(8), -32001, "INVALID_STATE"),
        );
        for id in [9, 10] {
            helper.call(id, "Detach", json!({}), &wire_result(id, json!({})));
        }
        helper.status(11, "ready", 0);
        helper.shutdown(12);
    }
    {
        let session = root.session();
        let mut helper = Helper::spawn(&session, true);
        helper.hello(1, true);
        helper.input.take();
        helper.finish(0);
    }
}

const DESCRIPTOR: [u8; 56] = [
    b'F', b'S', b'G', b'C', 1, 0, 0, 0, 2, 0, 0, 0, 2, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 1, 0, 0, 0,
    0, 0, 0, 0, 0xef, 0xcd, 0xab, 0x89, 0x67, 0x45, 0x23, 0xf1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0,
];

const CPU_BGRA: [u8; 56] = [
    b'F', b'S', b'G', b'C', 1, 0, 0, 0, 2, 0, 0, 0, 2, 0, 0, 0, 2, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 56, 0, 0, 0, 8, 0, 0, 0, 16, 0, 0, 0, 0, 0, 0, 0,
];

fn put_u32(header: &mut [u8], offset: usize, value: u32) {
    header[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64(header: &mut [u8], offset: usize, value: u64) {
    header[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

#[test]
fn frame_layout_rejects_faults_in_order_and_preserves_u64_handle() {
    use GameCaptureFrameError as Error;
    assert_eq!(GAME_CAPTURE_FRAME_HEADER_BYTES, 56);
    assert_eq!(GAME_CAPTURE_WIRE_VERSION, 1);
    assert_eq!(GAME_CAPTURE_RING_SLOTS, 3);
    assert_eq!(GAME_CAPTURE_MAX_PAYLOAD_BYTES, 132_710_400);
    assert_eq!(GAME_CAPTURE_FLAG_CPU_PAYLOAD, 1);
    assert_eq!(GAME_CAPTURE_FLAG_DX11_HANDLE, 2);

    let expected = GameCaptureFrameHeader {
        width: 2,
        height: 2,
        pixel_format: GamePixelFormat::Rgba8,
        frame_seq: 1,
        shared_handle: 0xf123_4567_89ab_cdef,
        flags: 2,
        data_offset: 0,
        stride_bytes: 0,
        payload_len: 0,
    };
    assert_eq!(encode_game_capture_frame_header(&expected), Ok(DESCRIPTOR));
    assert_eq!(
        decode_game_capture_frame_header(&DESCRIPTOR, 56).unwrap(),
        expected
    );
    assert_eq!(
        decode_game_capture_frame_header(&DESCRIPTOR, 57),
        Err(Error::FileLength)
    );

    let mut bytes = CPU_BGRA;
    bytes[..4].copy_from_slice(b"BAD!");
    bytes[4] = 2;
    bytes[6] = 1;
    put_u32(&mut bytes, 16, 7);
    put_u32(&mut bytes, 8, 0);
    put_u64(&mut bytes, 24, 0);
    put_u32(&mut bytes, 20, 3);
    put_u64(&mut bytes, 32, 5);
    put_u32(&mut bytes, 40, 55);
    put_u32(&mut bytes, 44, 9);
    put_u64(&mut bytes, 48, u64::MAX);
    assert_eq!(
        decode_game_capture_frame_header(&bytes[..55], 55),
        Err(Error::HeaderLength)
    );
    for (error, offset, length) in [
        (Error::Magic, 0, 4),
        (Error::Version, 4, 2),
        (Error::Reserved, 6, 2),
        (Error::PixelFormat, 16, 4),
        (Error::Dimensions, 8, 4),
        (Error::Sequence, 24, 8),
        (Error::Flags, 20, 4),
        (Error::Handle, 32, 8),
        (Error::DataOffset, 40, 4),
        (Error::Stride, 44, 4),
        (Error::PayloadLength, 48, 8),
    ] {
        assert_eq!(decode_game_capture_frame_header(&bytes, 73), Err(error));
        bytes[offset..offset + length].copy_from_slice(&CPU_BGRA[offset..offset + length]);
    }
    assert_eq!(
        decode_game_capture_frame_header(&bytes, 73),
        Err(Error::FileLength)
    );
    assert_eq!(
        decode_game_capture_frame_header(&bytes, 71),
        Err(Error::FileLength)
    );
    let cpu = decode_game_capture_frame_header(&bytes, 72).unwrap();
    assert_eq!(
        cpu,
        GameCaptureFrameHeader {
            width: 2,
            height: 2,
            pixel_format: GamePixelFormat::Bgra8,
            frame_seq: 1,
            shared_handle: 0,
            flags: 1,
            data_offset: 56,
            stride_bytes: 8,
            payload_len: 16,
        }
    );
    assert_eq!(encode_game_capture_frame_header(&cpu), Ok(CPU_BGRA));
    for (offset, invalid, error) in [
        (8, 7681, Error::Dimensions),
        (12, 0, Error::Dimensions),
        (8, u32::MAX, Error::Dimensions),
        (20, 0, Error::Flags),
        (20, 4, Error::Flags),
        (40, 0, Error::DataOffset),
        (44, 4, Error::Stride),
        (44, 268, Error::Stride),
    ] {
        let mut invalid_bytes = CPU_BGRA;
        put_u32(&mut invalid_bytes, offset, invalid);
        assert_eq!(
            decode_game_capture_frame_header(&invalid_bytes, 72),
            Err(error)
        );
    }
    let wrong_offset = GameCaptureFrameHeader {
        data_offset: 55,
        payload_len: u64::MAX,
        ..cpu
    };
    assert_eq!(
        encode_game_capture_frame_header(&wrong_offset),
        Err(Error::DataOffset)
    );
    let invalid_handle = GameCaptureFrameHeader {
        shared_handle: 0,
        ..expected
    };
    assert_eq!(
        encode_game_capture_frame_header(&invalid_handle),
        Err(Error::Handle)
    );

    for (width, height) in [(7680, 4320), (4320, 7680)] {
        let mut max = CPU_BGRA;
        let stride = width * 4;
        put_u32(&mut max, 8, width);
        put_u32(&mut max, 12, height);
        put_u32(&mut max, 44, stride);
        put_u64(&mut max, 48, 132_710_400);
        let header = decode_game_capture_frame_header(&max, 132_710_456).unwrap();
        assert_eq!(
            (header.width, header.height, header.stride_bytes),
            (width, height, stride)
        );
        assert_eq!(encode_game_capture_frame_header(&header), Ok(max));

        let length = u64::from(stride + 4) * u64::from(height);
        put_u32(&mut max, 44, stride + 4);
        put_u64(&mut max, 48, length);
        assert_eq!(
            decode_game_capture_frame_header(&max, 56 + length),
            Err(Error::PayloadLength)
        );
        let padded = GameCaptureFrameHeader {
            stride_bytes: stride + 4,
            payload_len: length,
            ..header
        };
        assert_eq!(
            encode_game_capture_frame_header(&padded),
            Err(Error::PayloadLength)
        );
    }
}

const BGRA_1: [u8; 16] = [
    0xc0, 0x40, 1, 0xff, 0xc0, 0x40, 2, 0xff, 0xc0, 0x41, 1, 0xff, 0xc0, 0x41, 2, 0xff,
];
const RGBA_1: [u8; 16] = [
    1, 0x40, 0xc0, 0xff, 2, 0x40, 0xc0, 0xff, 1, 0x41, 0xc0, 0xff, 2, 0x41, 0xc0, 0xff,
];
const RGBA_2: [u8; 16] = [
    2, 0x40, 0xc0, 0xff, 3, 0x40, 0xc0, 0xff, 2, 0x41, 0xc0, 0xff, 3, 0x41, 0xc0, 0xff,
];
const RGBA_4: [u8; 16] = [
    4, 0x40, 0xc0, 0xff, 5, 0x40, 0xc0, 0xff, 4, 0x41, 0xc0, 0xff, 5, 0x41, 0xc0, 0xff,
];
const RGBA_5: [u8; 16] = [
    5, 0x40, 0xc0, 0xff, 6, 0x40, 0xc0, 0xff, 5, 0x41, 0xc0, 0xff, 6, 0x41, 0xc0, 0xff,
];

fn slot(session: &GameCaptureSessionDir, index: u8) -> PathBuf {
    session.path().join(format!("slot-{index}.fsgc"))
}

fn assert_pixels(receiver: &mut GameCaptureReceiver, timeout: Duration, pixels: &[u8]) {
    let mut calls = 0;
    assert!(receiver
        .receive(timeout, &mut |view| {
            calls += 1;
            assert!(matches!(view.format, NativePixelFormat::Rgba8));
            assert_eq!((view.width, view.height, view.stride), (2, 2, 8));
            assert_eq!(view.data, pixels);
        })
        .unwrap());
    assert_eq!(calls, 1);
}

fn no_frame(receiver: &mut GameCaptureReceiver, timeout: Duration) {
    assert!(!receiver
        .receive(timeout, &mut |_| panic!("unexpected frame"))
        .unwrap());
}

#[test]
fn helper_publishes_rgba_bgra_and_wraps_slot_indices() {
    let root = Root::new();
    let session = root.session();
    let mut helper = Helper::spawn(&session, true);
    let mut receiver = GameCaptureReceiver::open(session.path(), 0).unwrap();
    no_frame(&mut receiver, Duration::ZERO);
    helper.hello(1, true);
    helper.attach(2);
    helper.publish(3, "bgra8", 1);
    assert_eq!(
        fs::read(slot(&session, 0)).unwrap(),
        [&CPU_BGRA[..], &BGRA_1].concat()
    );
    assert_pixels(&mut receiver, Duration::ZERO, &RGBA_1);
    helper.publish(4, "rgba8", 2);
    let mut rgba_header = CPU_BGRA;
    put_u32(&mut rgba_header, 16, 1);
    put_u64(&mut rgba_header, 24, 2);
    assert_eq!(
        fs::read(slot(&session, 1)).unwrap(),
        [&rgba_header[..], &RGBA_2].concat()
    );
    helper.publish(5, "bgra8", 3);
    helper.publish(6, "rgba8", 4);
    helper.status(7, "attached", 4);
    let mut names = fs::read_dir(session.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect::<Vec<_>>();
    names.sort_unstable();
    assert_eq!(
        names,
        ["slot-0.fsgc", "slot-1.fsgc", "slot-2.fsgc"].map(std::ffi::OsString::from)
    );
    for (index, sequence) in [(0, 4), (1, 2), (2, 3)] {
        let bytes = fs::read(slot(&session, index)).unwrap();
        let header = decode_game_capture_frame_header(&bytes[..56], bytes.len() as u64).unwrap();
        assert_eq!(header.frame_seq, sequence);
    }
    assert_pixels(&mut receiver, Duration::from_millis(5), &RGBA_4);
    let waiting = Instant::now();
    no_frame(&mut receiver, Duration::from_millis(25));
    assert!(waiting.elapsed() >= Duration::from_millis(25));
    let last_commit = fs::read(slot(&session, 0)).unwrap();
    helper.call(8, "Detach", json!({}), &wire_result(8, json!({})));
    helper.status(9, "ready", 0);
    assert_eq!(fs::read(slot(&session, 0)).unwrap(), last_commit);
    helper.attach(10);
    helper.status(11, "attached", 0);
    no_frame(&mut receiver, Duration::ZERO);
    helper.publish(12, "rgba8", 5);
    assert_pixels(&mut receiver, Duration::ZERO, &RGBA_5);
    helper.shutdown(13);
}

fn write_slot(path: &Path, bytes: &[u8]) {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path).unwrap().write_all(bytes).unwrap();
}

fn rejected_slot(session: &GameCaptureSessionDir, bytes: &[u8], index: u8) {
    let path = slot(session, index);
    write_slot(&path, bytes);
    let mut receiver = GameCaptureReceiver::open(session.path(), 0).unwrap();
    assert!(matches!(
        receiver.receive(Duration::ZERO, &mut |_| panic!(
            "invalid slot was delivered"
        )),
        Err(TextureShareError::InvalidFrame(_)),
    ));
    fs::remove_file(path).unwrap();
}

#[cfg(unix)]
fn unix_slot_checks(root: &Root, session: &GameCaptureSessionDir, bytes: &[u8]) {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let set_mode =
        |path: &Path, mode| fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    let mut receiver = GameCaptureReceiver::open(session.path(), 0).unwrap();
    for mode in [0o750, 0o1700] {
        set_mode(session.path(), mode);
        assert!(matches!(
            GameCaptureReceiver::open(session.path(), 0),
            Err(TextureShareError::Backend(_))
        ));
        assert!(matches!(
            receiver.receive(Duration::ZERO, &mut |_| panic!("unsafe directory was read")),
            Err(TextureShareError::Backend(_)),
        ));
    }
    set_mode(session.path(), 0o700);

    let path = slot(session, 0);
    write_slot(&path, bytes);
    for mode in [0o640, 0o4600] {
        set_mode(&path, mode);
        assert!(matches!(
            receiver.receive(Duration::ZERO, &mut |_| panic!("unsafe slot mode was read")),
            Err(TextureShareError::Backend(_)),
        ));
    }
    fs::remove_file(&path).unwrap();

    let outside = root.0.join("outside.fsgc");
    write_slot(&outside, bytes);
    symlink(&outside, &path).unwrap();
    assert!(receiver
        .receive(Duration::ZERO, &mut |_| panic!("followed a slot symlink"))
        .is_err());
    fs::remove_file(&path).unwrap();
    fs::hard_link(&outside, &path).unwrap();
    assert!(receiver
        .receive(Duration::ZERO, &mut |_| panic!("accepted a hard link"))
        .is_err());
    fs::remove_file(&path).unwrap();
    assert_eq!(fs::read(outside).unwrap(), bytes);

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::{
            ffi::{c_char, c_int, CString},
            os::unix::ffi::OsStrExt,
        };

        unsafe extern "C" {
            #[cfg(target_os = "linux")]
            fn mkfifo(path: *const c_char, mode: u32) -> c_int;
            #[cfg(target_os = "macos")]
            fn mkfifo(path: *const c_char, mode: u16) -> c_int;
        }
        let c_path = CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: The path is NUL-terminated and belongs to this test's private session.
        assert_eq!(
            unsafe { mkfifo(c_path.as_ptr(), 0o600) },
            0,
            "{}",
            io::Error::last_os_error()
        );
        let (tx, rx) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let outcome =
                receiver.receive(Duration::from_millis(5), &mut |_| panic!("read from FIFO"));
            let _ = tx.send(outcome);
        });
        assert!(rx.recv_timeout(WAIT).expect("FIFO open blocked").is_err());
        fs::remove_file(path).unwrap();
    }
}

#[cfg(windows)]
fn install_noninherited_slot_acl(path: &Path) {
    use std::{ffi::c_void, os::windows::ffi::OsStrExt, ptr};

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl: *const u16,
            revision: u32,
            descriptor: *mut *mut c_void,
            size: *mut u32,
        ) -> i32;
        fn SetFileSecurityW(path: *const u16, information: u32, descriptor: *const c_void) -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LocalFree(memory: *mut c_void) -> *mut c_void;
    }

    // A protected, explicit LocalSystem ACE on a disposable slot lacks the required inheritance.
    let sddl: Vec<_> = "D:P(A;;FA;;;SY)(A;;FA;;;OW)\0".encode_utf16().collect();
    let path: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut descriptor = ptr::null_mut();
    // SAFETY: Both strings are NUL-terminated. Windows allocates the descriptor, which is freed
    // after SetFileSecurityW. Only the test-created slot's DACL is changed.
    unsafe {
        assert_ne!(
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                1,
                &mut descriptor,
                ptr::null_mut()
            ),
            0,
            "{}",
            io::Error::last_os_error(),
        );
        let changed = SetFileSecurityW(path.as_ptr(), 0x8000_0004, descriptor);
        let error = io::Error::last_os_error();
        LocalFree(descriptor);
        assert_ne!(changed, 0, "{error}");
    }
}

#[cfg(windows)]
fn windows_slot_checks(root: &Root) {
    let session = root.session();
    let mut helper = Helper::spawn(&session, true);
    let mut receiver = GameCaptureReceiver::open(session.path(), 0).unwrap();
    for timeout in [Duration::ZERO, Duration::from_millis(5)] {
        no_frame(&mut receiver, timeout);
    }
    helper.hello(1, true);
    helper.attach(2);
    helper.publish(3, "bgra8", 1);
    assert_pixels(&mut receiver, Duration::from_millis(5), &RGBA_1);
    install_noninherited_slot_acl(&slot(&session, 0));
    for timeout in [Duration::ZERO, Duration::from_millis(5)] {
        no_frame(&mut receiver, timeout);
        let mut fresh = GameCaptureReceiver::open(session.path(), 0).unwrap();
        assert!(matches!(
            fresh.receive(timeout, &mut |_| panic!(
                "accepted a slot with an explicit DACL"
            )),
            Err(TextureShareError::Backend(_)),
        ));
    }
    helper.publish(4, "rgba8", 2);
    helper.publish(5, "rgba8", 3);
    let original = fs::read(slot(&session, 0)).unwrap();
    helper.call(
        6,
        "PublishSyntheticFrame",
        json!({"width":2,"height":2,"pixelFormat":"rgba8"}),
        &wire_error(Some(6), -32003, "TRANSPORT_ERROR"),
    );
    helper.finish(1);
    assert_eq!(fs::read(slot(&session, 0)).unwrap(), original);
}

#[test]
fn receiver_rejects_unsafe_leaves_and_normalizes_padded_bgra() {
    let root = Root::new();
    let session = root.session();
    let mut padded_header = CPU_BGRA;
    put_u32(&mut padded_header, 44, 12);
    put_u64(&mut padded_header, 48, 24);
    let padded = [
        &padded_header[..],
        &[
            3, 2, 1, 4, 7, 6, 5, 8, 0xaa, 0xbb, 0xcc, 0xdd, 11, 10, 9, 12, 15, 14, 13, 16, 0xee,
            0xff, 0xdd, 0xcc,
        ],
    ]
    .concat();
    #[cfg(unix)]
    unix_slot_checks(&root, &session, &padded);
    #[cfg(windows)]
    windows_slot_checks(&root);

    rejected_slot(&session, &padded, 1);
    rejected_slot(&session, &DESCRIPTOR, 0);
    rejected_slot(&session, &padded[..55], 0);
    rejected_slot(&session, &padded[..padded.len() - 1], 0);

    write_slot(&slot(&session, 0), &padded);
    write_slot(&slot(&session, 1), b"corrupt sibling");
    write_slot(&session.path().join("slot-2.tmp"), &padded);
    let mut receiver = GameCaptureReceiver::open(session.path(), 0).unwrap();
    assert_pixels(
        &mut receiver,
        Duration::ZERO,
        &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16],
    );
    fs::remove_file(slot(&session, 1)).unwrap();
    no_frame(&mut receiver, Duration::ZERO);
}

#[test]
fn receiver_feeds_native_backend_and_render_frame() {
    let root = Root::new();
    let session = root.session();
    let owned_path = session.path().to_owned();
    let mut helper = Helper::spawn(&session, true);
    helper.hello(1, true);
    helper.attach(2);
    helper.publish(3, "bgra8", 1);
    let open = |floor| {
        let receiver = GameCaptureReceiver::open(session.path(), floor).unwrap();
        let backend = TextureShareNativeBackend::for_game_capture(receiver);
        let target = NativeCaptureTarget::parse("wgc:window:0x1a").unwrap();
        let mut config = NativeCaptureConfig::new(target, 2, 2, 30);
        config.start_timeout = WAIT;
        HybridCaptureSource::new(Box::new(backend), config, None).unwrap()
    };
    let mut source = open(0);
    let frame: flat_render::Frame = source.capture_frame().unwrap();
    assert_eq!(source.state(), HybridState::Native);
    assert_eq!((frame.width, frame.height), (2, 2));
    assert_eq!(frame.data.as_slice(), RGBA_1);

    assert_eq!(source.stats().native_frames, 1);
    source.stop_handle().stop();
    assert!(source.capture_frame().is_err());
    drop(source);

    let mut pending = open(1);
    let stop = pending.stop_handle();
    let (entered, reader_entered) = mpsc::sync_channel(1);
    let (done, reader_done) = mpsc::sync_channel(1);
    let reader = thread::spawn(move || {
        entered.send(()).unwrap();
        let result = pending.capture_frame();
        let _ = done.send((result, pending));
    });
    reader_entered.recv_timeout(WAIT).unwrap();
    assert!(matches!(
        reader_done.recv_timeout(Duration::from_millis(25)),
        Err(mpsc::RecvTimeoutError::Timeout),
    ));
    stop.stop();
    let (result, mut pending) = reader_done
        .recv_timeout(NATIVE_STOP_TIMEOUT)
        .expect("stop did not interrupt the pending read");
    assert!(result.is_err());
    reader.join().unwrap();
    helper.publish(4, "rgba8", 2);
    assert!(pending.capture_frame().is_err());
    assert_eq!(pending.stats().native_frames, 0);
    let started = Instant::now();
    drop(pending);
    assert!(started.elapsed() < NATIVE_STOP_TIMEOUT + Duration::from_millis(500));

    helper.shutdown(5);
    drop(helper);
    assert!(
        owned_path.is_dir(),
        "helper must leave the owned directory to its parent"
    );
    drop(session);
    assert!(!owned_path.exists());
}
