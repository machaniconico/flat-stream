use flat_core::{
    OutputConfig, StreamOrientation, StreamPlatform, StreamTarget, VideoCodec, VideoEncoderKind,
};
use flat_output::{
    whip::{WhipError, WhipIceServer},
    FfmpegConfig, OutputError, OutputStats, StreamUrl,
};
use flat_render::Frame;
use flat_studio::{
    diagnostics::{build_diagnostic_bundle, DiagnosticBundleInput},
    engine::StudioEngine,
    multistream::{
        ReconnectClock, ReconnectPolicy, StreamEncoder, StreamResilience, StreamSpawner,
    },
    whip::{
        resolve_whip_reference, WhipEncoder, WhipMediaConfig, WhipMediaFactory, WhipMediaSample,
        WhipMediaTransport, WhipReceiverFeedback, WhipReferenceKind, WhipSignalClient,
    },
    StreamTargetRequest, StreamTargetStatus,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, VecDeque},
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    slice,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering::SeqCst},
        mpsc, Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const TOKEN: &str = "S7-bearer-native.+/=";
const TOKEN_TWO: &str = "S7-bearer-second";
const RESOURCE: &str = "S7-private-resource";
const TURN: &str = "S7-turn-credential";
const OFFER: &str = "v=0\r\ns=S7 café offer\r\nt=0 0\r\n";
const ANSWER: &str = "v=0\r\ns=S7 answer\r\nt=0 0\r\n";
const LEGACY: &str = "rtmps://legacy.example.test/live/control";
const OPTIONS_LINK: &str = "<stun:options.example.test>; rel=ice-server";
const ANSWER_LINK: &str =
    "<turn:answer.example.test>; rel=ice-server; username=s7-user; credential=S7-turn-credential";
const WAIT: Duration = Duration::from_secs(8);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Request {
    method: String,
    target: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }
}

struct Reply {
    status: u16,
    reason: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    stall: bool,
}

impl Reply {
    fn status(status: u16) -> Self {
        Self {
            status,
            reason: "Fixture".into(),
            headers: vec![],
            body: vec![],
            stall: false,
        }
    }

    fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    fn body(mut self, body: impl AsRef<[u8]>) -> Self {
        self.body = body.as_ref().into();
        self
    }

    fn redirect(status: u16, location: &str) -> Self {
        Self::status(status).header("Location", location)
    }

    fn created(location: &str) -> Self {
        Self::redirect(201, location)
            .header("Content-Type", "application/sdp")
            .body(ANSWER)
    }

    fn send(self, mut socket: TcpStream) {
        let mut head = format!(
            "HTTP/1.1 {} {}\r\nConnection: close\r\nContent-Length: {}\r\n",
            self.status,
            self.reason,
            self.body.len()
        );
        for (name, value) in self.headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str("\r\n");
        // An oversized answer can be rejected while the fixture is still writing.
        let _ = socket
            .write_all(head.as_bytes())
            .and_then(|()| socket.write_all(&self.body));
    }
}

type Journal = Arc<Mutex<Vec<String>>>;

struct Server {
    addr: SocketAddr,
    requests: Arc<Mutex<Vec<Request>>>,
    replies: Arc<Mutex<VecDeque<Reply>>>,
    stop: Option<mpsc::Sender<()>>,
    closing: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Server {
    fn new(replies: impl IntoIterator<Item = Reply>) -> Self {
        Self::logged(replies, Journal::default())
    }

    fn logged(replies: impl IntoIterator<Item = Reply>, log: Journal) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::<Request>::new()));
        let replies = Arc::new(Mutex::new(replies.into_iter().collect::<VecDeque<_>>()));
        let (stop, stopped) = mpsc::channel();
        let closing = Arc::new(AtomicBool::new(false));
        let worker = {
            let (requests, replies, closing) = (requests.clone(), replies.clone(), closing.clone());
            thread::spawn(move || {
                for incoming in listener.incoming() {
                    let mut socket = incoming.unwrap();
                    if closing.load(SeqCst) {
                        break;
                    }
                    socket.set_read_timeout(Some(WAIT)).unwrap();
                    socket.set_write_timeout(Some(WAIT)).unwrap();
                    let request = read_request(&mut socket);
                    log.lock()
                        .unwrap()
                        .push(format!("{} {}", request.method, request.target));
                    requests.lock().unwrap().push(request);
                    let reply = replies
                        .lock()
                        .unwrap()
                        .pop_front()
                        .unwrap_or_else(|| Reply::status(418));
                    if reply.stall {
                        // Hold the connection open without headers until the fixture is dropped.
                        let _ = stopped.recv_timeout(WAIT);
                        break;
                    }
                    reply.send(socket);
                }
            })
        };
        Self {
            addr,
            requests,
            replies,
            stop: Some(stop),
            closing,
            worker: Some(worker),
        }
    }

    fn queue(&self, replies: impl IntoIterator<Item = Reply>) {
        self.replies.lock().unwrap().extend(replies);
    }

    fn wire(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    fn tagged(&self, path: &str) -> String {
        format!("whip://{}{path}", self.addr)
    }

    fn endpoint(&self, path: &str, token: Option<&str>) -> StreamUrl {
        StreamUrl::parse(&self.tagged(path))
            .unwrap()
            .with_whip_bearer(token)
            .unwrap()
    }

    fn seen(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }

    fn targets(&self) -> Vec<(String, String)> {
        self.seen()
            .into_iter()
            .map(|r| (r.method, r.target))
            .collect()
    }

    fn count(&self, method: &str) -> usize {
        self.seen().iter().filter(|r| r.method == method).count()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.closing.store(true, SeqCst);
        drop(self.stop.take());
        let _ = TcpStream::connect_timeout(&self.addr, WAIT);
        let result = self.worker.take().unwrap().join();
        if !thread::panicking() {
            result.unwrap();
        }
    }
}

fn read_request(socket: &mut TcpStream) -> Request {
    let mut reader = BufReader::new(socket);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let mut request_line = line.split_ascii_whitespace();
    let method = request_line.next().unwrap().into();
    let target = request_line.next().unwrap().into();
    let mut headers = BTreeMap::<String, String>::new();
    loop {
        line.clear();
        assert_ne!(reader.read_line(&mut line).unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        let (name, value) = line.split_once(':').unwrap();
        headers.insert(name.to_ascii_lowercase(), value.trim().into());
    }
    let len = headers
        .get("content-length")
        .map_or(0, |value| value.parse().unwrap());
    let mut body = vec![0; len];
    reader.read_exact(&mut body).unwrap();
    Request {
        method,
        target,
        headers,
        body,
    }
}

fn routes(server: &Server, expected: &[(&str, &str)]) {
    let actual = server.targets();
    assert!(
        actual
            .iter()
            .map(|(method, path)| (method.as_str(), path.as_str()))
            .eq(expected.iter().copied()),
        "{actual:?}"
    );
}

fn auth(request: &Request, token: Option<&str>) {
    assert_eq!(
        request.header("authorization"),
        token.map(|value| format!("Bearer {value}")).as_deref()
    );
    assert!(!request.target.contains("Bearer"));
    for token in [TOKEN, TOKEN_TWO] {
        assert!(!request.target.contains(token));
    }
}

fn post(request: &Request, token: Option<&str>) {
    assert_eq!(request.method, "POST");
    assert_eq!(request.body, OFFER.as_bytes());
    assert_eq!(request.header("content-type"), Some("application/sdp"));
    assert_eq!(request.header("accept"), Some("application/sdp"));
    auth(request, token);
}

fn delete(request: &Request, token: Option<&str>) {
    assert_eq!(request.method, "DELETE");
    assert!(request.body.is_empty());
    auth(request, token);
}

fn safe(text: &str, secrets: &[&str]) {
    for secret in secrets {
        let escaped = serde_json::to_string(secret).unwrap();
        let encoded: String = secret
            .bytes()
            .map(|byte| {
                if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                    char::from(byte).to_string()
                } else {
                    format!("%{byte:02X}")
                }
            })
            .collect();
        for spelling in [*secret, &escaped[1..escaped.len() - 1], &encoded] {
            assert!(!text.contains(spelling), "synthetic WHIP data leaked");
        }
    }
}

fn session_error(server: &Server, path: &str, expected: WhipError) {
    let error = WhipSignalClient::new()
        .create_session(&server.endpoint(path, Some(TOKEN)), OFFER)
        .unwrap_err();
    assert_eq!(error, expected);
    safe(
        &format!("{error} {error:?} {error:#?}"),
        &[TOKEN, RESOURCE, TURN],
    );
}

#[test]
fn whip_post_sets_headers_and_delete_resolves_relative_resource() {
    let server = Server::new([
        Reply::redirect(201, "sessions/one?opaque=%2F%2b")
            .header(
                "Content-Type",
                "Application/SDP; version=1; label=\"ascii-safe\"",
            )
            .header("Link", ANSWER_LINK)
            .body(ANSWER),
        Reply::status(204),
    ]);
    let client = WhipSignalClient::new();
    let mut session = client
        .create_session(&server.endpoint("/api/v1/publish", Some(TOKEN)), OFFER)
        .unwrap();
    assert_eq!(session.answer_sdp().as_bytes(), ANSWER.as_bytes());
    assert_eq!(
        session.ice_servers(),
        [WhipIceServer {
            url: "turn:answer.example.test".into(),
            username: Some("s7-user".into()),
            credential: Some(TURN.into()),
        }]
    );
    safe(
        &format!("{session:?}"),
        &[TOKEN, TURN, "sessions/one", "opaque=%2F%2b"],
    );
    client.delete_session(&mut session).unwrap();
    client.delete_session(&mut session).unwrap();
    routes(
        &server,
        &[
            ("POST", "/api/v1/publish"),
            ("DELETE", "/api/v1/sessions/one?opaque=%2F%2b"),
        ],
    );
    let requests = server.seen();
    post(&requests[0], Some(TOKEN));
    delete(&requests[1], Some(TOKEN));
}

#[test]
fn whip_anonymous_and_cross_origin_delete_never_receive_authorization() {
    let client = WhipSignalClient::new();
    let same = Server::new([Reply::created("/gone"), Reply::status(204)]);
    let mut session = client
        .create_session(&same.endpoint("/offer", None), OFFER)
        .unwrap();
    client.delete_session(&mut session).unwrap();
    routes(&same, &[("POST", "/offer"), ("DELETE", "/gone")]);
    post(&same.seen()[0], None);
    delete(&same.seen()[1], None);
    for network_path in [false, true] {
        let other = Server::new([Reply::status(204)]);
        let location = if network_path {
            format!("//{}/resource?opaque=x%2Fy%3Dz", other.addr)
        } else {
            other.wire("/resource?opaque=x%2Fy%3Dz")
        };
        let original = Server::new([Reply::created(&location)]);
        let mut session = client
            .create_session(&original.endpoint("/offer", Some(TOKEN)), OFFER)
            .unwrap();
        client.delete_session(&mut session).unwrap();
        routes(&original, &[("POST", "/offer")]);
        routes(&other, &[("DELETE", "/resource?opaque=x%2Fy%3Dz")]);
        let offer = &original.seen()[0];
        let cleanup = &other.seen()[0];
        post(offer, Some(TOKEN));
        delete(cleanup, None);
        assert_ne!(original.addr.port(), other.addr.port());
        assert_eq!(
            offer.header("host"),
            Some(original.addr.to_string().as_str())
        );
        assert_eq!(
            cleanup.header("host"),
            Some(other.addr.to_string().as_str())
        );
    }
}

#[test]
fn whip_post_redirects_preserve_sdp_and_never_forward_cross_origin_bearer() {
    let original = Server::new([]);
    let other = Server::new([Reply::redirect(307, &original.wire("/return/hop/final"))]);
    original.queue([
        Reply::redirect(307, "../next/publish"),
        Reply::redirect(308, &other.wire("/cross/offer")),
        Reply::created("sessions/returned?x=2"),
        Reply::status(204),
    ]);
    let client = WhipSignalClient::new();
    let mut session = client
        .create_session(&original.endpoint("/root/start/offer", Some(TOKEN)), OFFER)
        .unwrap();
    client.delete_session(&mut session).unwrap();
    client.delete_session(&mut session).unwrap();
    routes(
        &original,
        &[
            ("POST", "/root/start/offer"),
            ("POST", "/root/next/publish"),
            ("POST", "/return/hop/final"),
            ("DELETE", "/return/hop/sessions/returned?x=2"),
        ],
    );
    routes(&other, &[("POST", "/cross/offer")]);
    let requests = original.seen();
    post(&requests[0], Some(TOKEN));
    post(&requests[1], Some(TOKEN));
    post(&other.seen()[0], None);
    post(&requests[2], None);
    delete(&requests[3], None);

    for valid in [true, false] {
        let original = Server::new([]);
        let location = original.wire("/original-resource?opaque=3");
        let created = Reply::created(&location);
        let other = Server::new([if valid {
            created
        } else {
            created.body(" \r\n")
        }]);
        original.queue([
            Reply::redirect(308, &other.wire("/cross/final")),
            Reply::status(204),
        ]);
        let result = client.create_session(&original.endpoint("/offer", Some(TOKEN)), OFFER);
        if valid {
            let mut session = result.unwrap();
            client.delete_session(&mut session).unwrap();
            client.delete_session(&mut session).unwrap();
        } else {
            assert_eq!(result.unwrap_err(), WhipError::InvalidAnswer);
        }
        routes(
            &original,
            &[
                ("POST", "/offer"),
                ("DELETE", "/original-resource?opaque=3"),
            ],
        );
        routes(&other, &[("POST", "/cross/final")]);
        post(&original.seen()[0], Some(TOKEN));
        post(&other.seen()[0], None);
        delete(&original.seen()[1], None);
    }
}

#[test]
fn whip_rejects_redirect_downgrade_unsafe_uri_loops_and_delete_redirects() {
    use WhipError::{DeleteStatus, RedirectRejected};
    let trap = Server::new([]);
    let target = trap.wire("/unsent");
    let credentialed = format!("http://user@{}/unsent", trap.addr);
    for reply in [
        Reply::redirect(301, &target),
        Reply::redirect(302, &target),
        Reply::redirect(303, &target),
        Reply::status(307),
        Reply::redirect(307, ""),
        Reply::redirect(307, &target).header("location", &target),
        Reply::redirect(307, "http://nonloopback.invalid/unsent"),
        Reply::redirect(307, &credentialed),
        Reply::redirect(307, "http:/unsent"),
        Reply::redirect(308, "whip://127.0.0.1/unsent"),
        Reply::redirect(307, "///unsent"),
        Reply::redirect(307, "/next?opaque=invalid"),
        Reply::redirect(308, &format!("/next/{TOKEN}")),
    ] {
        let server = Server::new([reply]);
        session_error(&server, "/offer", RedirectRejected);
        routes(&server, &[("POST", "/offer")]);
        assert!(trap.seen().is_empty());
    }
    let cycle = Server::new([
        Reply::redirect(307, "/next"),
        Reply::redirect(308, "/a/../offer"),
    ]);
    session_error(&cycle, "/offer", RedirectRejected);
    routes(&cycle, &[("POST", "/offer"), ("POST", "/next")]);
    let limit =
        Server::new(["/one", "/two", "/three", "/four"].map(|path| Reply::redirect(307, path)));
    session_error(&limit, "/offer", RedirectRejected);
    routes(
        &limit,
        &[
            ("POST", "/offer"),
            ("POST", "/one"),
            ("POST", "/two"),
            ("POST", "/three"),
        ],
    );

    let client = WhipSignalClient::new();
    let server = Server::new([Reply::created("/delete"), Reply::redirect(307, &target)]);
    let mut session = client
        .create_session(&server.endpoint("/offer", Some(TOKEN)), OFFER)
        .unwrap();
    assert_eq!(client.delete_session(&mut session), Err(DeleteStatus(307)));
    client.delete_session(&mut session).unwrap();
    routes(&server, &[("POST", "/offer"), ("DELETE", "/delete")]);
    assert!(trap.seen().is_empty());
}

#[test]
fn whip_reference_policy_checks_origin_and_security_before_network_io() {
    use WhipReferenceKind::{PostRedirect, SessionResource};
    let original = StreamUrl::parse("whips://EXAMPLE.test:443/api/offer").unwrap();
    let current = tauri::Url::parse("https://example.test/api/offer").unwrap();
    for (reference, expected, same) in [
        (
            "https://EXAMPLE.TEST:443/new",
            "https://example.test/new",
            true,
        ),
        ("https://example.test/new", "https://example.test/new", true),
        ("../next", "https://example.test/next", true),
        (
            "?opaque=%2F",
            "https://example.test/api/offer?opaque=%2F",
            true,
        ),
        ("//EXAMPLE.test/next", "https://example.test/next", true),
        ("https://OTHER.test/new", "https://other.test/new", false),
        (
            "//example.test:444/new",
            "https://example.test:444/new",
            false,
        ),
    ] {
        let (url, origin) =
            resolve_whip_reference(&original, &current, reference, SessionResource).unwrap();
        assert_eq!(url.as_str(), expected);
        assert_eq!(origin, same);
    }
    let (_, same) =
        resolve_whip_reference(&original, &current, "https://other.test/x", PostRedirect).unwrap();
    assert!(!same);
    for bad in [
        "http://127.0.0.1/next",
        "http://localhost/next",
        "/%00",
        "/%7f",
        "/%5c/x",
        "/a\\b",
        "https://@example.test/new",
        "https://u:p@example.test/new",
        "file:///tmp/next",
        "https:opaque",
        "///example.test/next",
        "/with#fragment",
        "/bad%2X",
        "/with space",
    ] {
        for (kind, expected) in [
            (PostRedirect, WhipError::RedirectRejected),
            (SessionResource, WhipError::UnsafeLocation),
        ] {
            assert_eq!(
                resolve_whip_reference(&original, &current, bad, kind),
                Err(expected),
                "{bad:?}"
            );
        }
    }
    let current = tauri::Url::parse("http://127.0.0.1:7000/offer").unwrap();
    let original = StreamUrl::parse("whip://127.0.0.1:7000/offer").unwrap();
    for alias in [
        "127.1",
        "2130706433",
        "127.0.0.2",
        "[0:0:0:0:0:0:0:1]",
        "[::ffff:127.0.0.1]",
    ] {
        assert_eq!(
            resolve_whip_reference(
                &original,
                &current,
                &format!("//{alias}/next"),
                PostRedirect
            ),
            Err(WhipError::RedirectRejected)
        );
    }
}

#[test]
fn whip_created_response_requires_sdp_and_one_safe_location() {
    use WhipError::{
        InvalidAnswer, InvalidAnswerType, InvalidOffer, MissingLocation, UnsafeLocation,
    };
    for (reply, expected) in [
        (Reply::status(201), MissingLocation),
        (Reply::created("  "), MissingLocation),
        (
            Reply::created("/usable").header("location", "/second"),
            UnsafeLocation,
        ),
        (Reply::created("javascript:opaque"), UnsafeLocation),
        (Reply::created("/x/../offer"), UnsafeLocation),
        (Reply::created(&format!("/private/{TOKEN}")), UnsafeLocation),
    ] {
        let server = Server::new([reply]);
        session_error(&server, "/offer", expected);
        routes(&server, &[("POST", "/offer")]);
    }
    for (reply, expected) in [
        (
            Reply::redirect(201, "/usable").body(ANSWER),
            InvalidAnswerType,
        ),
        (
            Reply::redirect(201, "/usable")
                .header("Content-Type", "text/plain")
                .body(ANSWER),
            InvalidAnswerType,
        ),
        (
            Reply::redirect(201, "/usable")
                .header("Content-Type", "application/sdp; broken")
                .body(ANSWER),
            InvalidAnswerType,
        ),
        (
            Reply::created("/usable").header("content-type", "application/sdp"),
            InvalidAnswerType,
        ),
        (Reply::created("/usable").body(" \r\n\t"), InvalidAnswer),
        (
            Reply::created("/usable").body(vec![b'x'; 256 * 1024 + 1]),
            InvalidAnswer,
        ),
        (
            Reply::created("/usable").body([0x76, 0x3d, 0xff]),
            InvalidAnswer,
        ),
    ] {
        let server = Server::new([reply, Reply::status(503)]);
        session_error(&server, "/offer", expected);
        routes(&server, &[("POST", "/offer"), ("DELETE", "/usable")]);
        delete(&server.seen()[1], Some(TOKEN));
    }
    let server = Server::new([]);
    let client = WhipSignalClient::new();
    for offer in ["", " \r\n\t", &"x".repeat(256 * 1024 + 1)] {
        assert_eq!(
            client
                .create_session(&server.endpoint("/offer", None), offer)
                .unwrap_err(),
            InvalidOffer
        );
    }
    assert!(server.seen().is_empty());
}

#[test]
fn whip_http_errors_are_fixed_and_retry_after_is_typed() {
    use WhipError::*;
    for (status, retry, error, display, retryable) in [
        (
            401,
            vec![],
            Unauthorized,
            "WHIP authentication required (HTTP 401)",
            false,
        ),
        (
            403,
            vec![],
            Forbidden,
            "WHIP access denied (HTTP 403)",
            false,
        ),
        (
            405,
            vec![],
            MethodNotAllowed,
            "WHIP method not allowed (HTTP 405)",
            false,
        ),
        (
            406,
            vec![],
            NotAcceptable,
            "WHIP answer format not acceptable (HTTP 406)",
            false,
        ),
        (
            415,
            vec![],
            UnsupportedMediaType,
            "WHIP offer media type unsupported (HTTP 415)",
            false,
        ),
        (
            429,
            vec![" 7 "],
            RateLimited {
                retry_after_seconds: Some(7),
            },
            "WHIP rate limited (HTTP 429)",
            true,
        ),
        (
            429,
            vec!["+7"],
            RateLimited {
                retry_after_seconds: None,
            },
            "WHIP rate limited (HTTP 429)",
            true,
        ),
        (
            429,
            vec!["7", "7"],
            RateLimited {
                retry_after_seconds: None,
            },
            "WHIP rate limited (HTTP 429)",
            true,
        ),
        (
            500,
            vec!["7"],
            Server {
                status: 500,
                retry_after_seconds: None,
            },
            "WHIP server error (HTTP 500)",
            true,
        ),
        (
            503,
            vec!["0"],
            Server {
                status: 503,
                retry_after_seconds: Some(0),
            },
            "WHIP server error (HTTP 503)",
            true,
        ),
        (
            503,
            vec!["Wed, 21 Oct 2015 07:28:00 GMT"],
            Server {
                status: 503,
                retry_after_seconds: None,
            },
            "WHIP server error (HTTP 503)",
            true,
        ),
        (
            503,
            vec!["2", "3"],
            Server {
                status: 503,
                retry_after_seconds: None,
            },
            "WHIP server error (HTTP 503)",
            true,
        ),
        (
            599,
            vec![],
            Server {
                status: 599,
                retry_after_seconds: None,
            },
            "WHIP server error (HTTP 599)",
            true,
        ),
        (
            200,
            vec!["8"],
            UnexpectedStatus(200),
            "Unexpected WHIP response (HTTP 200)",
            false,
        ),
    ] {
        let mut reply = Reply::status(status)
            .header("Location", &format!("/whip/resource/{RESOURCE}"))
            .header("X-Fixture", TOKEN)
            .body(format!("{TOKEN} {RESOURCE}"));
        reply.reason = format!("{TOKEN} {RESOURCE}");
        for value in &retry {
            reply = reply.header("Retry-After", value);
        }
        let server = self::Server::new([reply]);
        let actual = WhipSignalClient::new()
            .create_session(&server.endpoint("/offer", Some(TOKEN)), OFFER)
            .unwrap_err();
        let expected_delay = match error {
            RateLimited {
                retry_after_seconds,
            }
            | Server {
                retry_after_seconds,
                ..
            } => retry_after_seconds,
            _ => None,
        };
        assert_eq!(actual, error);
        assert_eq!(actual.retry_after_seconds(), expected_delay);
        assert_eq!(actual.is_retryable(), retryable);
        assert_eq!(actual.to_string(), display);
        assert_eq!(format!("{actual:?}"), format!("{error:?}"));
        safe(&format!("{actual} {actual:#?}"), &[TOKEN, RESOURCE]);
        routes(&server, &[("POST", "/offer")]);
    }
}

#[test]
fn whip_delete_is_idempotent_and_bounded_even_when_server_stalls() {
    let client = WhipSignalClient::new();
    for (reply, expected) in [
        (Reply::status(200), Ok(())),
        (Reply::status(204), Ok(())),
        (Reply::status(404), Ok(())),
        (Reply::status(410), Ok(())),
        (
            Reply::status(500).body(TOKEN),
            Err(WhipError::DeleteStatus(500)),
        ),
        (
            Reply {
                stall: true,
                ..Reply::status(204)
            },
            Err(WhipError::Timeout),
        ),
    ] {
        let server = Server::new([Reply::created(&format!("/whip/resource/{RESOURCE}")), reply]);
        let mut session = client
            .create_session(&server.endpoint("/offer", Some(TOKEN)), OFFER)
            .unwrap();
        let began = Instant::now();
        let result = client.delete_session(&mut session);
        assert!(began.elapsed() < Duration::from_secs(3));
        assert_eq!(result, expected);
        if let Err(error) = result {
            safe(&format!("{error} {error:?}"), &[TOKEN, RESOURCE]);
        }
        client.delete_session(&mut session).unwrap();
        assert_eq!(server.count("DELETE"), 1);
        delete(&server.seen()[1], Some(TOKEN));
    }
}

type MediaStart = (u32, u32, u32, VideoCodec, u32, u16);
type ReceivedMedia = (u32, u32, usize, Vec<Vec<f32>>);

#[derive(Default)]
struct Peer {
    answer_error: Option<WhipError>,
    answer_gate: Mutex<Option<mpsc::Receiver<()>>>,
    entered_answer: AtomicBool,
    unconfirmed: bool,
    fail: AtomicBool,
    stops: AtomicU64,
    starts: Mutex<Vec<MediaStart>>,
    offer_ice: Mutex<Vec<WhipIceServer>>,
    answer_ice: Mutex<Vec<WhipIceServer>>,
    received: Mutex<Vec<ReceivedMedia>>,
    samples: Mutex<VecDeque<WhipMediaSample>>,
}

struct Transport {
    peer: Arc<Peer>,
    log: Journal,
    generation: usize,
    counters: [u64; 2],
}

impl WhipMediaTransport for Transport {
    fn start(
        &mut self,
        config: &WhipMediaConfig,
        ice: &[WhipIceServer],
    ) -> Result<String, WhipError> {
        self.log
            .lock()
            .unwrap()
            .push(format!("offer {}", self.generation));
        self.peer.starts.lock().unwrap().push((
            config.width,
            config.height,
            config.fps,
            config.video_codec,
            config.video_bitrate_kbps,
            config.audio_channels,
        ));
        self.peer
            .offer_ice
            .lock()
            .unwrap()
            .extend(ice.iter().cloned());
        Ok(OFFER.into())
    }

    fn accept_answer(&mut self, answer: &str, ice: &[WhipIceServer]) -> Result<(), WhipError> {
        assert_eq!(answer, ANSWER);
        self.log
            .lock()
            .unwrap()
            .push(format!("answer {}", self.generation));
        self.peer
            .answer_ice
            .lock()
            .unwrap()
            .extend(ice.iter().cloned());
        self.peer.entered_answer.store(true, SeqCst);
        if let Some(gate) = self.peer.answer_gate.lock().unwrap().take() {
            gate.recv_timeout(WAIT).map_err(|_| WhipError::Timeout)?;
        }
        self.peer.answer_error.clone().map_or(Ok(()), Err)
    }

    fn send_video_audio(&mut self, frame: &Frame, audio: &[&[f32]]) -> Result<(), WhipError> {
        if self.peer.fail.load(SeqCst) {
            return Err(WhipError::MediaFailed);
        }
        self.peer.received.lock().unwrap().push((
            frame.width,
            frame.height,
            frame.data.len(),
            audio.iter().map(|track| track.to_vec()).collect(),
        ));
        Ok(())
    }

    fn poll_telemetry(&mut self) -> Result<WhipMediaSample, WhipError> {
        if self.peer.fail.load(SeqCst) {
            return Err(WhipError::MediaFailed);
        }
        if let Some(sample) = self.peer.samples.lock().unwrap().pop_front() {
            self.counters = [sample.video_frames_sent, sample.transport_dropped_frames];
            return Ok(sample);
        }
        Ok(WhipMediaSample {
            video_frames_sent: self.counters[0],
            transport_dropped_frames: self.counters[1],
            ..Default::default()
        })
    }

    fn stop(&mut self) -> Result<(), WhipError> {
        self.peer.stops.fetch_add(1, SeqCst);
        self.log
            .lock()
            .unwrap()
            .push(format!("stop {}", self.generation));
        if self.peer.unconfirmed {
            Err(WhipError::StopUnconfirmed)
        } else {
            Ok(())
        }
    }
}

fn factory(peers: &[Arc<Peer>], log: Journal) -> Arc<WhipMediaFactory> {
    let peers = peers.to_vec();
    let index = AtomicU64::new(0);
    Arc::new(move |_| {
        let generation = index.fetch_add(1, SeqCst) as usize;
        let peer = peers
            .get(generation)
            .expect("unexpected WHIP media generation")
            .clone();
        Ok(Box::new(Transport {
            peer,
            generation,
            log: log.clone(),
            counters: [0; 2],
        }))
    })
}

fn config(width: u32, height: u32, bitrate: u32) -> WhipMediaConfig {
    WhipMediaConfig {
        width,
        height,
        fps: 20,
        video_codec: VideoCodec::H264,
        video_bitrate_kbps: bitrate,
        audio_bitrate_kbps: 128,
        sample_rate: 48000,
        audio_channels: 2,
    }
}

fn engine() -> Arc<StudioEngine> {
    let engine = StudioEngine::new_with_manual_output_ticks_for_test();
    let mut project = engine.get_project();
    project.dual_canvas.landscape.width = 160;
    project.dual_canvas.landscape.height = 90;
    project.dual_canvas.landscape.fps = 20;
    project.dual_canvas.portrait.width = 90;
    project.dual_canvas.portrait.height = 160;
    project.dual_canvas.portrait.fps = 20;
    engine.update_dual_canvas(project.dual_canvas);
    engine
        .update_output_config(OutputConfig {
            width: 160,
            height: 90,
            fps: 20,
            rtmp_url: None,
            encoder: VideoEncoderKind::X264,
            video_codec: VideoCodec::H264,
            dynamic_bitrate: false,
            video_bitrate_kbps: 2_000,
            ..project.output
        })
        .unwrap();
    Arc::new(engine)
}

fn request(id: &str, url: &str, token: Option<&str>) -> StreamTargetRequest {
    StreamTargetRequest {
        id: id.into(),
        name: format!("Destination {id}"),
        platform: StreamPlatform::Custom,
        orientation: StreamOrientation::Landscape,
        enabled: true,
        url: Some(url.into()),
        url_base: None,
        stream_key: token.map(str::to_owned),
        video_bitrate_kbps: None,
    }
}

fn definition(id: &str, url: &str, enabled: bool) -> StreamTarget {
    StreamTarget {
        id: id.into(),
        name: format!("Destination {id}"),
        platform: StreamPlatform::Custom,
        orientation: StreamOrientation::Landscape,
        enabled,
        url_base: url.into(),
        video_bitrate_kbps: None,
    }
}

struct LegacyEncoder(OutputStats);
impl StreamEncoder for LegacyEncoder {
    fn write(&mut self, _: &Frame, _: &[&[f32]]) -> Result<(), OutputError> {
        self.0.video_frames += 1;
        Ok(())
    }
    fn stats(&self) -> OutputStats {
        self.0.clone()
    }
    fn finish(self: Box<Self>) -> Result<OutputStats, OutputError> {
        Ok(self.0)
    }
}

fn mixed_spawner(
    media: Arc<WhipMediaFactory>,
    legacy: Arc<Mutex<Vec<String>>>,
) -> Arc<StreamSpawner> {
    Arc::new(move |ffmpeg: &FfmpegConfig, url: &StreamUrl| {
        if url.is_whip() {
            let media_config = WhipMediaConfig {
                video_codec: ffmpeg.video_codec,
                ..config(ffmpeg.width, ffmpeg.height, ffmpeg.video_bitrate_kbps)
            };
            let transport = media(&media_config).map_err(OutputError::Whip)?;
            return WhipEncoder::start(media_config, url.clone(), transport)
                .map(|encoder| Box::new(encoder) as Box<dyn StreamEncoder>)
                .map_err(OutputError::Whip);
        }
        legacy.lock().unwrap().push(url.as_str().to_owned());
        Ok(Box::new(LegacyEncoder(OutputStats {
            live: true,
            ..Default::default()
        })))
    })
}

#[derive(Default)]
struct Clock(AtomicU64);
impl ReconnectClock for Clock {
    fn now_ms(&self) -> u64 {
        self.0.load(SeqCst)
    }
}

fn resilience(clock: &Arc<Clock>) -> StreamResilience {
    StreamResilience::new(ReconnectPolicy::default(), clock.clone())
}

fn row(engine: &StudioEngine, id: &str) -> StreamTargetStatus {
    engine
        .get_output_stats()
        .stream_targets
        .into_iter()
        .find(|row| row.id == id)
        .expect("target row")
}

fn until(description: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !ready() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {description}"
        );
        thread::yield_now();
    }
}

fn tick_until(engine: &StudioEngine, description: &str, mut ready: impl FnMut() -> bool) {
    until(description, || {
        engine.tick_output_health_for_test(0, None);
        ready()
    });
}

fn ready_session(resource: &str) -> [Reply; 2] {
    [Reply::status(204), Reply::created(resource)]
}

#[test]
fn whip_options_are_advisory_and_use_only_the_original_endpoint() {
    let client = WhipSignalClient::new();
    for discovery in [204, 403, 307] {
        let alternative = Server::new([]);
        let server = Server::new([
            Reply::status(discovery)
                .header("Link", OPTIONS_LINK)
                .header("Location", &alternative.wire("/advisory")),
            Reply::created("/session").header("Link", ANSWER_LINK),
            Reply::status(204),
        ]);
        let log = Journal::default();
        let peer = Arc::new(Peer::default());
        let settings = config(160, 90, 2_000);
        let transport = factory(slice::from_ref(&peer), log)(&settings).unwrap();
        let encoder = WhipEncoder::start(
            settings,
            server.endpoint("/original", Some(TOKEN)),
            transport,
        )
        .unwrap();
        let offer_ice = peer.offer_ice.lock().unwrap();
        let expected = if discovery == 204 {
            vec!["stun:options.example.test"]
        } else {
            vec![]
        };
        assert_eq!(
            offer_ice
                .iter()
                .map(|server| server.url.as_str())
                .collect::<Vec<_>>(),
            expected
        );
        assert!(peer
            .answer_ice
            .lock()
            .unwrap()
            .iter()
            .any(|server| server.url == "turn:answer.example.test"
                && server.credential.as_deref() == Some(TURN)));
        Box::new(encoder).finish().unwrap();
        routes(
            &server,
            &[
                ("OPTIONS", "/original"),
                ("POST", "/original"),
                ("DELETE", "/session"),
            ],
        );
        let options = &server.seen()[0];
        auth(options, Some(TOKEN));
        assert!(options.body.is_empty());
        assert_eq!(options.header("origin"), None);
        assert_eq!(options.header("access-control-request-method"), None);
        assert!(alternative.seen().is_empty());
    }
    let server = Server::new([Reply::status(200).header("Link", OPTIONS_LINK)]);
    assert_eq!(
        client.discover_ice_servers(&server.endpoint("/advisory", None))[0].url,
        "stun:options.example.test"
    );
    auth(&server.seen()[0], None);
}

#[test]
fn whip_capability_and_preflight_use_registered_runtime() {
    // The test process keeps its own PATH when other cases run concurrently.
    const ISOLATED: &str = "FLAT_WHIP_S7_PREFLIGHT_ISOLATED";
    if std::env::var_os(ISOLATED).is_none() {
        let empty_path = tempfile::tempdir().unwrap();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "whip_capability_and_preflight_use_registered_runtime",
            ])
            .env(ISOLATED, "1")
            .env("PATH", empty_path.path())
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "{}",
            String::from_utf8_lossy(&child.stdout)
        );
        return;
    }
    let engine = engine();
    let explicit = "whips://example.test/whip";
    let caps = || {
        let wire = serde_json::to_value(engine.get_system_capabilities()).unwrap();
        assert!(wire.get("whip_available").is_none());
        wire
    };
    let report = |url| serde_json::to_value(engine.run_preflight_check(url)).unwrap();
    fn check<'a>(report: &'a Value, id: &str) -> Option<&'a Value> {
        report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == id)
    }
    assert_eq!(caps()["whipAvailable"], false);
    let unavailable = report(Some(explicit));
    assert_eq!(
        unavailable["checks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["id"] == "whip_support")
            .count(),
        1
    );
    assert_eq!(
        check(&unavailable, "whip_support").unwrap(),
        &json!({
            "id":"whip_support", "label":"WHIP 出力", "severity":"fail", "detail":"WHIP output is unavailable",
            "hint":"WHIP に対応したデスクトップ環境を使用してください。",
        })
    );
    let url_check = check(&unavailable, "stream_url").unwrap();
    assert_eq!(url_check["severity"], "pass");
    assert_eq!(url_check["detail"], "WHIP の URL 形式は有効です");
    assert!(url_check["hint"].is_null());
    assert_eq!(
        check(&report(Some("whips://bad_host/x")), "stream_url").unwrap()["severity"],
        "fail"
    );
    for id in ["ffmpeg", "encoder"] {
        assert_ne!(check(&unavailable, id).unwrap()["severity"], "fail");
    }
    assert_eq!(caps()["ffmpegAvailable"], false);
    assert_eq!(check(&unavailable, "ffmpeg").unwrap()["severity"], "warn");
    assert_eq!(check(&unavailable, "encoder").unwrap()["severity"], "warn");
    assert_eq!(
        engine
            .start_whip_streaming(Some(explicit.into()), None)
            .unwrap_err(),
        WhipError::Unavailable.to_string()
    );
    engine
        .set_stream_targets(vec![
            definition("disabled", explicit, false),
            definition("legacy", LEGACY, true),
        ])
        .unwrap();
    assert!(check(&report(Some(LEGACY)), "whip_support").is_none());
    engine
        .set_stream_targets(vec![definition("enabled", explicit, true)])
        .unwrap();
    assert!(check(&report(Some(LEGACY)), "whip_support").is_some());
    engine.set_whip_media_factory(Some(factory(&[], Journal::default())));
    assert_eq!(caps()["whipAvailable"], true);
    assert!(check(&report(Some(explicit)), "whip_support").is_none());
    engine.set_whip_media_factory(None);
    assert_eq!(caps()["whipAvailable"], false);
    assert!(check(&report(Some(explicit)), "whip_support").is_some());
}

#[test]
fn whip_single_and_mixed_targets_use_normal_engine_entry_points() {
    let engine = engine();
    let server = Server::new([
        Reply::status(204),
        Reply::created("/single"),
        Reply::status(204),
        Reply::status(204),
        Reply::created("/anonymous"),
        Reply::status(204),
    ]);
    let offers = Arc::new(AtomicU64::new(0));
    engine.set_whip_media_factory(Some({
        let offers = offers.clone();
        Arc::new(move |_| {
            offers.fetch_add(1, SeqCst);
            Err(WhipError::UnsupportedCodec)
        })
    }));
    for raw in [server.wire("/offer"), "https://example.test/offer".into()] {
        assert_eq!(
            engine.start_whip_streaming(Some(raw), None).unwrap_err(),
            WhipError::InvalidEndpoint.to_string()
        );
    }
    assert_eq!(offers.load(SeqCst), 0);
    assert!(server.seen().is_empty());
    assert_eq!(
        engine
            .start_whip_streaming(Some("WhIpS://example.test/offer".into()), None)
            .unwrap_err(),
        WhipError::UnsupportedCodec.to_string()
    );
    assert_eq!(offers.load(SeqCst), 1);

    let single = Arc::new(Peer::default());
    let anonymous = Arc::new(Peer::default());
    engine.set_whip_media_factory(Some(factory(
        &[single.clone(), anonymous],
        Journal::default(),
    )));
    let before = engine.export_project_json().unwrap();
    assert!(
        engine
            .start_whip_streaming(Some(server.tagged("/offer")), Some(TOKEN.into()))
            .unwrap()
            .live
    );
    assert_eq!(engine.export_project_json().unwrap(), before);
    engine.stop_streaming().unwrap();
    assert!(
        engine
            .start_streaming(Some(server.tagged("/offer")))
            .unwrap()
            .live
    );
    engine.stop_streaming().unwrap();
    let seen = server.seen();
    post(&seen[1], Some(TOKEN));
    delete(&seen[2], Some(TOKEN));
    post(&seen[4], None);
    delete(&seen[5], None);
    assert_eq!(single.stops.load(SeqCst), 1);
    assert_eq!(
        *single.starts.lock().unwrap(),
        [(160, 90, 20, VideoCodec::H264, 2_000, 2)]
    );

    let a = Arc::new(Peer::default());
    let b = Arc::new(Peer::default());
    let media = factory(&[a.clone(), b.clone()], Journal::default());
    engine.set_whip_media_factory(Some(media.clone()));
    let legacy = Arc::new(Mutex::new(Vec::new()));
    let spawn = mixed_spawner(media, legacy.clone());
    let disabled_server = Server::new([]);
    let server = Server::new([
        Reply::status(204),
        Reply::created("/a"),
        Reply::status(204),
        Reply::created("/b"),
        Reply::status(204),
        Reply::status(204),
    ]);
    let endpoint = server.tagged("/same");
    let mut second = request("b", &endpoint, Some(TOKEN_TWO));
    second.orientation = StreamOrientation::Portrait;
    second.video_bitrate_kbps = Some(1400);
    second.url_base = second.url.take();
    let mut disabled = request("off", &disabled_server.tagged("/off"), Some("S7-unused"));
    disabled.enabled = false;
    let rows = engine
        .start_multi_stream_with(
            vec![
                request("a", &endpoint, Some(TOKEN)),
                second,
                request("legacy", LEGACY, None),
                disabled,
            ],
            &*spawn,
        )
        .unwrap();
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|row| row.live));
    assert_eq!(*legacy.lock().unwrap(), [LEGACY.to_owned()]);
    let requests = server.seen();
    post(&requests[1], Some(TOKEN));
    post(&requests[3], Some(TOKEN_TWO));
    assert_eq!(requests[1].target, requests[3].target);
    assert!(disabled_server.seen().is_empty());
    assert_eq!(row(&engine, "a").endpoint, "whip://[REDACTED]");
    let tick = || engine.tick_output_health_for_test(1, None);
    tick();
    tick_until(&engine, "both oriented WHIP frames", || {
        !a.received.lock().unwrap().is_empty() && !b.received.lock().unwrap().is_empty()
    });
    let a_frame = a.received.lock().unwrap()[0].clone();
    let b_frame = b.received.lock().unwrap()[0].clone();
    for (frame, (w, h)) in [(a_frame.clone(), (160, 90)), (b_frame.clone(), (90, 160))] {
        assert_eq!((frame.0, frame.1, frame.2), (w, h, (w * h * 4) as usize));
        assert_eq!(frame.3.len(), 1);
        assert!(!frame.3[0].is_empty());
        assert_eq!(frame.3[0].len() % 2, 0);
    }
    assert_eq!(a_frame.3, b_frame.3);
    assert_eq!(
        *b.starts.lock().unwrap(),
        [(90, 160, 20, VideoCodec::H264, 1400, 2)]
    );
    engine.stop_stream_target("a").unwrap();
    assert!(row(&engine, "b").live && row(&engine, "legacy").live);
    engine.stop_streaming().unwrap();
    let deletes: Vec<_> = server
        .seen()
        .into_iter()
        .filter(|r| r.method == "DELETE")
        .collect();
    assert_eq!(deletes.len(), 2);
    assert_eq!(deletes[0].target, "/a");
    assert_eq!(deletes[1].target, "/b");
    delete(&deletes[0], Some(TOKEN));
    delete(&deletes[1], Some(TOKEN_TWO));
}

#[test]
fn whip_media_answer_failure_and_worker_stop_clean_up_created_resources() {
    let engine = engine();
    let log = Journal::default();
    let failed = Arc::new(Peer {
        answer_error: Some(WhipError::InvalidAnswer),
        ..Default::default()
    });
    let live = Arc::new(Peer::default());
    let server = Server::logged(
        ready_session("/provisional")
            .into_iter()
            .chain([Reply::status(204)])
            .chain(ready_session("/live"))
            .chain([Reply::status(500)]),
        log.clone(),
    );
    engine.set_whip_media_factory(Some(factory(&[failed.clone(), live.clone()], log.clone())));
    assert_eq!(
        engine
            .start_whip_streaming(Some(server.tagged("/offer")), None)
            .unwrap_err(),
        WhipError::InvalidAnswer.to_string()
    );
    assert!(!engine.get_output_stats().streaming.live);
    assert_eq!(failed.stops.load(SeqCst), 1);
    assert!(
        engine
            .start_whip_streaming(Some(server.tagged("/offer")), None)
            .unwrap()
            .live
    );
    assert!(!engine.stop_streaming().unwrap().live);
    assert_eq!(live.stops.load(SeqCst), 1);
    assert_eq!(server.count("DELETE"), 2);
    let history = log.lock().unwrap();
    for (stopped, deleted) in [
        ("stop 0", "DELETE /provisional"),
        ("stop 1", "DELETE /live"),
    ] {
        assert!(
            history.iter().position(|s| s == stopped).unwrap()
                < history.iter().position(|s| s == deleted).unwrap()
        );
    }
    drop(history);

    let stalled = Arc::new(Peer {
        unconfirmed: true,
        ..Default::default()
    });
    let successor = Arc::new(Peer::default());
    let server = Server::new(
        ready_session("/unconfirmed")
            .into_iter()
            .chain([Reply::status(204)]),
    );
    let clock = Arc::new(Clock::default());
    let spawner = mixed_spawner(
        factory(&[stalled.clone(), successor.clone()], Journal::default()),
        Arc::default(),
    );
    engine
        .start_multi_stream_resilient(
            vec![
                request("whip", &server.tagged("/offer"), None),
                request("legacy", LEGACY, None),
            ],
            spawner,
            resilience(&clock),
        )
        .unwrap();
    stalled.fail.store(true, SeqCst);
    engine.tick_output_health_for_test(1, None);
    tick_until(&engine, "unconfirmed stop barrier", || {
        let status = serde_json::to_value(row(&engine, "whip")).unwrap();
        status["last_error_code"] == "stop_unconfirmed"
    });
    let status = row(&engine, "whip");
    assert!(!status.live && !status.reconnecting && !status.retry_available);
    assert!(engine.retry_stream_reconnect(Some("whip".into())).is_err());
    clock.0.store(600_000, SeqCst);
    engine.tick_output_health_for_test(1, None);
    assert_eq!(server.count("POST"), 1);
    assert!(successor.starts.lock().unwrap().is_empty());
    assert!(row(&engine, "legacy").live);
}

#[test]
fn whip_reconnect_retires_old_generation_and_honors_retry_after() {
    for ending in ["unauthorized", "waiting", "inflight"] {
        let engine = engine();
        let log = Journal::default();
        let first = Arc::new(Peer::default());
        let rejected = Arc::new(Peer::default());
        let second = Arc::new(Peer::default());
        let final_peer = Arc::new(Peer::default());
        let (release, gate) = mpsc::channel();
        if ending == "inflight" {
            *final_peer.answer_gate.lock().unwrap() = Some(gate);
        }
        let server = Server::logged(
            ready_session("/generation-one")
                .into_iter()
                .chain([
                    Reply::status(204),
                    Reply::status(204),
                    Reply::status(429).header("Retry-After", "9"),
                ])
                .chain(ready_session("/generation-two"))
                .chain([Reply::status(204)]),
            log.clone(),
        );
        match ending {
            "unauthorized" => server.queue([Reply::status(204), Reply::status(401)]),
            "inflight" => server.queue(
                ready_session("/generation-orphan")
                    .into_iter()
                    .chain([Reply::status(204)]),
            ),
            _ => {}
        }
        let clock = Arc::new(Clock::default());
        let spawn = mixed_spawner(
            factory(
                &[
                    first.clone(),
                    rejected.clone(),
                    second.clone(),
                    final_peer.clone(),
                ],
                log.clone(),
            ),
            Arc::default(),
        );
        engine
            .start_multi_stream_resilient(
                vec![
                    request("whip", &server.tagged("/offer"), Some(TOKEN)),
                    request("legacy", LEGACY, None),
                ],
                spawn,
                resilience(&clock),
            )
            .unwrap();
        emit(&first, measured(100, 2, Some(50.0), Some(0.0)));
        tick_until(&engine, "first generation sample", || {
            row(&engine, "whip").rtt_ms == Some(50.0)
        });
        first.fail.store(true, SeqCst);
        engine.tick_output_health_for_test(1, None);
        tick_until(&engine, "first retry queued", || {
            row(&engine, "whip").reconnecting && first.stops.load(SeqCst) == 1
        });
        assert_eq!(row(&engine, "whip").rtt_ms, None);
        clock.0.store(1000, SeqCst);
        tick_until(&engine, "429 advisory to be installed", || {
            row(&engine, "whip").next_retry_in_ms == Some(9000)
        });
        assert_eq!(server.count("POST"), 2);
        assert_eq!(rejected.stops.load(SeqCst), 1);
        let _ = engine.retry_stream_reconnect(Some("whip".into()));
        assert_eq!(row(&engine, "whip").next_retry_in_ms, Some(9000));
        clock.0.store(9999, SeqCst);
        engine.tick_output_health_for_test(1, None);
        assert_eq!(row(&engine, "whip").next_retry_in_ms, Some(1));
        assert_eq!(server.count("POST"), 2);
        clock.0.store(10_000, SeqCst);
        tick_until(&engine, "fresh session", || row(&engine, "whip").live);
        assert_eq!(row(&engine, "whip").rtt_ms, None);
        assert!(row(&engine, "whip").frames_written >= 100);
        assert_eq!(row(&engine, "whip").network_dropped_frames, Some(2));
        emit(&first, measured(34_000, 100, Some(777.0), Some(100.0)));
        emit(&second, measured(5, 0, Some(4.0), Some(0.0)));
        tick_until(&engine, "new generation stats", || {
            row(&engine, "whip").rtt_ms == Some(4.0)
        });
        assert_eq!(row(&engine, "whip").frames_written, 105);
        assert_eq!(row(&engine, "whip").network_dropped_frames, Some(2));
        {
            let history = log.lock().unwrap();
            let stop = history.iter().position(|event| event == "stop 0").unwrap();
            let cleanup = history
                .iter()
                .position(|event| event == "DELETE /generation-one")
                .unwrap();
            let retry = history.iter().position(|event| event == "offer 1").unwrap();
            assert!(stop < cleanup && cleanup < retry);
        }
        for post_request in server.seen().iter().filter(|r| r.method == "POST") {
            post(post_request, Some(TOKEN));
        }
        second.fail.store(true, SeqCst);
        engine.tick_output_health_for_test(1, None);
        tick_until(&engine, "second retirement", || {
            row(&engine, "whip").reconnecting && second.stops.load(SeqCst) == 1
        });
        assert_eq!(row(&engine, "whip").rtt_ms, None);

        if ending == "waiting" {
            engine.stop_stream_target("whip").unwrap();
            clock.0.store(60_000, SeqCst);
            engine.tick_output_health_for_test(1, None);
            assert_eq!(server.count("POST"), 3);
        } else {
            clock.0.store(60_000, SeqCst);
            if ending == "unauthorized" {
                tick_until(&engine, "401 terminates retries", || {
                    let status = row(&engine, "whip");
                    !status.reconnecting
                        && status.last_error.as_deref()
                            == Some("WHIP authentication required (HTTP 401)")
                });
                assert!(!row(&engine, "whip").live);
                assert_eq!(row(&engine, "whip").next_retry_in_ms, None);
                clock.0.store(600_000, SeqCst);
                engine.tick_output_health_for_test(1, None);
                assert_eq!(server.count("POST"), 4);
            } else {
                tick_until(&engine, "inflight answer", || {
                    final_peer.entered_answer.load(SeqCst)
                });
                emit(&final_peer, measured(90, 0, Some(888.0), Some(1.0)));
                let (done, stopped) = mpsc::channel();
                let worker = engine.clone();
                thread::spawn(move || done.send(worker.stop_stream_target("whip")).unwrap());
                until("target detached before answer completes", || {
                    engine
                        .get_output_stats()
                        .stream_targets
                        .iter()
                        .all(|row| row.id != "whip")
                });
                release.send(()).unwrap();
                stopped.recv_timeout(WAIT).unwrap().unwrap();
                tick_until(&engine, "late orphan cleanup", || {
                    server.count("DELETE") == 3
                });
                assert_eq!(final_peer.stops.load(SeqCst), 1);
                assert!(final_peer.received.lock().unwrap().is_empty());
                assert_eq!(server.count("POST"), 4);
            }
        }
        assert!(row(&engine, "legacy").live);
        let output = engine.get_output_stats();
        assert_eq!(
            (output.streaming.rtt_ms, output.streaming.packet_loss_pct),
            (None, None)
        );
        assert!(output.stream_targets.iter().all(|r| r.rtt_ms.is_none()));
        engine.stop_streaming().unwrap();
        let deletes: Vec<_> = server
            .seen()
            .into_iter()
            .filter(|r| r.method == "DELETE")
            .collect();
        let expected = if ending == "inflight" {
            vec!["/generation-one", "/generation-two", "/generation-orphan"]
        } else {
            vec!["/generation-one", "/generation-two"]
        };
        assert_eq!(
            deletes
                .iter()
                .map(|r| r.target.as_str())
                .collect::<Vec<_>>(),
            expected
        );
        for request in deletes {
            delete(&request, Some(TOKEN));
        }
    }
}

fn emit(peer: &Peer, sample: WhipMediaSample) {
    peer.samples.lock().unwrap().push_back(sample);
}

fn measured(frames: u64, dropped: u64, rtt: Option<f64>, loss: Option<f64>) -> WhipMediaSample {
    WhipMediaSample {
        video_frames_sent: frames,
        transport_dropped_frames: dropped,
        receiver_feedback: Some(WhipReceiverFeedback::Measured {
            rtt_ms: rtt,
            packet_loss_pct: loss,
        }),
        ..Default::default()
    }
}

fn raw_report(frames: u64, dropped: u64, malformed: bool) -> WhipMediaSample {
    let ssrc = 0x1234_5678_u32;
    let mut packet = vec![0x81, if malformed { 200 } else { 201 }, 0, 7];
    packet.extend(42_u32.to_be_bytes());
    packet.extend(ssrc.to_be_bytes());
    packet.extend([64, 0, 0, 200]); // The packet-loss count must not become a frame count.
    packet.extend(0_u32.to_be_bytes()); // Last sequence number
    packet.extend(0_u32.to_be_bytes()); // Jitter
    packet.extend(0x10000_u32.to_be_bytes());
    packet.extend(0x8000_u32.to_be_bytes());
    WhipMediaSample {
        video_frames_sent: frames,
        transport_dropped_frames: dropped,
        receiver_feedback: Some(WhipReceiverFeedback::ReceiverReport {
            packet,
            arrival_ntp_short: 0x28000,
            media_ssrc: ssrc,
        }),
        ..Default::default()
    }
}

#[test]
fn whip_receiver_feedback_maps_to_live_gauges_and_network_frame_drops() {
    for raw in [true, false] {
        let engine = engine();
        let peer = Arc::new(Peer::default());
        let server = Server::new(
            ready_session("/session")
                .into_iter()
                .chain([Reply::status(204)]),
        );
        engine.set_whip_media_factory(Some(factory(slice::from_ref(&peer), Journal::default())));
        engine
            .start_whip_streaming(Some(server.tagged("/offer")), None)
            .unwrap();
        let sample = |frames, drops| {
            if raw {
                raw_report(frames, drops, false)
            } else {
                measured(frames, drops, Some(1000.0), Some(25.0))
            }
        };
        let send = |sample: WhipMediaSample| {
            let frames = sample.video_frames_sent;
            emit(&peer, sample);
            tick_until(&engine, "sample frames propagated", || {
                engine.get_output_stats().streaming.video_frames == frames
            });
            engine.get_output_stats().streaming
        };
        let baseline = send(sample(100, 0));
        assert_eq!(
            (baseline.rtt_ms, baseline.packet_loss_pct),
            (Some(1000.0), Some(25.0))
        );
        assert_eq!(baseline.network_dropped_frames.unwrap_or(0), 0);
        let next = send(sample(120, 2));
        assert_eq!(next.network_dropped_frames, Some(7));
        assert_eq!(next.dropped_frames, 7);
        for (frames, drops) in [(121, 7), (122, 7), (123, 7), (124, 8)] {
            let stats = send(sample(frames, 2));
            assert_eq!(stats.network_dropped_frames, Some(drops));
        }
        let mut explicit = sample(144, 5);
        explicit.network_drop_count_authoritative = true;
        assert_eq!(send(explicit).network_dropped_frames, Some(11));
        if raw {
            emit(&peer, raw_report(144, 5, true));
            tick_until(&engine, "malformed report consumed", || {
                peer.samples.lock().unwrap().is_empty()
            });
            let stats = engine.get_output_stats().streaming;
            assert!(stats.live);
            assert_eq!(
                (
                    stats.rtt_ms,
                    stats.packet_loss_pct,
                    stats.network_dropped_frames
                ),
                (Some(1000.0), Some(25.0), Some(11))
            );
        } else {
            let stats = send(measured(145, 5, Some(0.0), None));
            assert_eq!(
                (
                    stats.rtt_ms,
                    stats.packet_loss_pct,
                    stats.network_dropped_frames
                ),
                (Some(0.0), None, Some(11))
            );
            let stats = send(measured(146, 5, Some(-1.0), Some(101.0)));
            assert_eq!((stats.rtt_ms, stats.packet_loss_pct), (None, None));
            assert_eq!(
                send(measured(147, 5, Some(0.0), Some(0.0))).rtt_ms,
                Some(0.0)
            );
            // Gauge expiry is measured on a native monotonic clock even when reconnect time is fake.
            tick_until(&engine, "feedback age clears both gauges", || {
                let stats = engine.get_output_stats().streaming;
                stats.rtt_ms.is_none() && stats.packet_loss_pct.is_none()
            });
        }
        let stats = engine.stop_streaming().unwrap();
        assert_eq!((stats.rtt_ms, stats.packet_loss_pct), (None, None));
        assert_eq!(server.count("DELETE"), 1);
    }

    let engine = engine();
    let a = Arc::new(Peer::default());
    let b = Arc::new(Peer::default());
    let server = Server::new(
        ready_session("/row-a")
            .into_iter()
            .chain(ready_session("/row-b"))
            .chain([Reply::status(204), Reply::status(204)]),
    );
    let spawn = mixed_spawner(
        factory(&[a.clone(), b.clone()], Journal::default()),
        Arc::default(),
    );
    engine
        .start_multi_stream_with(
            vec![
                request("a", &server.tagged("/first"), None),
                request("b", &server.tagged("/second"), None),
            ],
            &*spawn,
        )
        .unwrap();
    emit(&a, measured(5, 0, Some(0.0), Some(20.0)));
    emit(&b, measured(10, 0, Some(10.0), Some(0.0)));
    tick_until(&engine, "independent target gauges", || {
        row(&engine, "a").rtt_ms == Some(0.0) && row(&engine, "b").rtt_ms == Some(10.0)
    });
    assert_eq!(row(&engine, "a").packet_loss_pct, Some(20.0));
    assert_eq!(row(&engine, "b").packet_loss_pct, Some(0.0));
    for stopped in [false, true] {
        if stopped {
            engine.stop_stream_target("a").unwrap();
        }
        let output = serde_json::to_value(engine.get_output_stats().streaming).unwrap();
        assert!(output.get("rtt_ms").is_none() && output.get("packet_loss_pct").is_none());
    }
    engine.stop_streaming().unwrap();
}

#[test]
fn whip_diagnostics_fail_closed_without_changing_v1_schema() {
    const ENDPOINT: &str = "s7-private-ingest";
    const QUERY: &str = "s7-private-query";
    const DECODED: &str = "S7/resource secret";
    const ENCODED: &str = "S7%252Fresource%2520secret";
    let engine = engine();
    let peer = Arc::new(Peer::default());
    let resource = format!("../whip/resource/{RESOURCE}/{ENCODED}?opaque={QUERY}");
    let server = Server::new([
        Reply::status(204).header("Link", OPTIONS_LINK),
        Reply::created(&resource).header("Link", ANSWER_LINK),
        Reply::status(204),
    ]);
    engine.set_whip_media_factory(Some(factory(slice::from_ref(&peer), Journal::default())));
    let url = server.tagged(&format!("/api/{ENDPOINT}"));
    engine
        .update_output_config(OutputConfig {
            rtmp_url: Some(url.clone()),
            ..engine.get_project().output
        })
        .unwrap();
    engine
        .start_whip_streaming(None, Some(TOKEN.into()))
        .unwrap();
    emit(&peer, measured(100, 0, Some(0.0), Some(25.0)));
    tick_until(&engine, "live diagnostics input", || {
        engine.get_output_stats().streaming.rtt_ms == Some(0.0)
    });
    assert!(peer
        .answer_ice
        .lock()
        .unwrap()
        .iter()
        .any(|server| server.url == "turn:answer.example.test"
            && server.credential.as_deref() == Some(TURN)));
    post(&server.seen()[1], Some(TOKEN));
    let needles = [
        TOKEN,
        TURN,
        RESOURCE,
        ENDPOINT,
        QUERY,
        &resource,
        DECODED,
        ENCODED,
        "S7%2Fresource%20secret",
    ];
    let status = engine.get_output_stats();
    safe(&serde_json::to_string(&status).unwrap(), &needles);
    let raw = engine.export_diagnostic_bundle().unwrap();
    safe(&raw, &needles);
    let bundle: Value = serde_json::from_str(&raw).unwrap();
    let fixture: Value = serde_json::from_str(include_str!(
        "../../src/test/fixtures/stream-health-diagnostic-v1.json"
    ))
    .unwrap();
    assert_eq!(bundle["schema_version"], 1);
    assert_eq!(bundle["output_settings"]["endpoint"], "whip://[REDACTED]");
    assert_eq!(
        bundle["output_status"]["single_stream_endpoint"],
        "whip://[REDACTED]"
    );
    fn keys(value: &Value) -> Vec<&str> {
        let mut keys: Vec<_> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        keys
    }
    assert_eq!(
        keys(&bundle["capabilities"]),
        [
            "available_encoders",
            "ffmpeg_available",
            "ffprobe_available",
            "native_audio",
            "native_capture",
            "recording_available",
            "streaming_available",
        ]
    );
    for field in ["recording", "streaming"] {
        assert_eq!(
            keys(&bundle["output_status"][field]),
            keys(&fixture["output_status"][field])
        );
    }
    let settings = engine.get_project().output;
    let caps = engine.get_system_capabilities();
    assert_eq!(
        build_diagnostic_bundle(DiagnosticBundleInput {
            mode: "desktop",
            os: "linux",
            app_version: Some("0.4.0"),
            exported_at_ms: 1_700_000_000_000.0,
            output_settings: &settings,
            output_status: &status,
            capabilities: Some(&caps),
            renderer: None,
            single_stream_url: Some(&url),
            stream_target_urls: &[],
            secret_candidates: &["Flat Stream"],
        })
        .unwrap_err()
        .to_string(),
        "Could not export a safe diagnostic bundle"
    );
    for (fixture, expected) in [
        (
            include_bytes!("../../src/test/fixtures/rust-core.json").as_slice(),
            "67d323ecdfc581dded765cf729b3c9df0f3aeb2bab44e66502b2f0bcdb58468c",
        ),
        (
            include_bytes!("../../src/test/fixtures/stream-health-diagnostic-v1.json").as_slice(),
            "cc054984b7ffe378e85e8685f31fd4b7c3d2edc69840752416f1dea38097b9f5",
        ),
    ] {
        let hash: String = sha256(fixture)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(hash, expected);
    }
    engine.stop_streaming().unwrap();
}
fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut message = data.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());
    for chunk in message.chunks(64) {
        let mut w = [0u32; 64];
        for (i, word) in chunk.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes(word.try_into().unwrap());
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let mut v = h;
        for i in 0..64 {
            let [a, b, c, d, e, f, g, hh] = v;
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            v = [t1.wrapping_add(t2), a, b, c, d.wrapping_add(t1), e, f, g];
        }
        for (state, value) in h.iter_mut().zip(v) {
            *state = state.wrapping_add(value);
        }
    }
    let mut out = [0u8; 32];
    for (chunk, word) in out.chunks_mut(4).zip(h) {
        chunk.copy_from_slice(&word.to_be_bytes());
    }
    out
}
