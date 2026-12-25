use crate::engine::{err, lock, StudioResult, StudioState};
use crate::oauth::{OAuthManager, OAuthProvider};
use flat_core::CommentItem;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{HashSet, VecDeque},
    io::{self, BufRead, BufReader, Read, Write},
    net::{TcpStream, ToSocketAddrs},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatPlatform {
    Twitch,
    YouTube,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatConnectConfig {
    pub platform: ChatPlatform,
    pub target: String,
    pub api_key: Option<String>,
    #[serde(default)]
    pub endpoint_override: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatStatus {
    pub connected: bool,
    pub platform: Option<ChatPlatform>,
    pub target: Option<String>,
    pub received_count: u64,
    pub last_error: Option<String>,
}

impl ChatConnectConfig {
    fn validate(&mut self) -> StudioResult<()> {
        if self.target.chars().any(char::is_control) {
            return Err("Invalid chat target".into());
        }
        let target = self.target.trim();
        let valid = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
        match self.platform {
            ChatPlatform::Twitch => {
                let channel = target.strip_prefix('#').unwrap_or(target).trim();
                if !(1..=32).contains(&channel.len()) || !channel.bytes().all(valid) {
                    return Err("Invalid Twitch channel".into());
                }
                self.target = channel.to_ascii_lowercase();
            }
            ChatPlatform::YouTube => {
                if !(3..=128).contains(&target.len())
                    || !target.bytes().all(|b| valid(b) || b == b'-')
                {
                    return Err("Invalid YouTube video or chat ID".into());
                }
                self.target = target.into();
                let key = self.api_key.as_deref().unwrap_or_default();
                if key.chars().any(char::is_control)
                    || (key.trim().is_empty() && self.endpoint_override.is_none())
                {
                    return Err("A valid YouTube API key is required".into());
                }
                self.api_key = Some(key.trim().into());
            }
        }
        if let Some(endpoint) = &mut self.endpoint_override {
            *endpoint = loopback_endpoint(self.platform, endpoint)
                .ok_or("Invalid loopback chat endpoint")?;
        }
        Ok(())
    }
}

// Rebuild the authority from known literals. Never resolve a caller-supplied hostname.
pub(crate) fn loopback_endpoint(platform: ChatPlatform, endpoint: &str) -> Option<String> {
    let (scheme, authority) = match platform {
        ChatPlatform::Twitch => ("", endpoint),
        ChatPlatform::YouTube => {
            let (scheme, rest) = endpoint.split_once("://")?;
            let prefix = match scheme {
                "http" => "http://",
                "https" => "https://",
                _ => return None,
            };
            (prefix, rest.strip_suffix('/').unwrap_or(rest))
        }
    };
    Some(format!("{scheme}{}", loopback_authority(authority)?))
}

pub(crate) fn loopback_authority(authority: &str) -> Option<String> {
    let (host, port) = authority.rsplit_once(':')?;
    let host = match host {
        "localhost" | "127.0.0.1" => "127.0.0.1",
        "[::1]" => "[::1]",
        _ => return None,
    };
    let port = port.parse::<std::num::NonZeroU16>().ok()?;
    Some(format!("{host}:{port}"))
}

#[derive(Default)]
pub(crate) struct ChatManager {
    status: Arc<Mutex<ChatStatus>>,
    worker: Option<(Arc<AtomicBool>, JoinHandle<()>)>,
}

impl ChatManager {
    pub(crate) fn connect(
        &mut self,
        config: ChatConnectConfig,
        scene: Arc<Mutex<StudioState>>,
    ) -> StudioResult<ChatStatus> {
        self.connect_with(config, scene, |config, session| match config.platform {
            ChatPlatform::Twitch => twitch(config, session).map_err(err),
            ChatPlatform::YouTube => {
                youtube(config, session, |request| parse_response(request.call()))
            }
        })
    }

    fn connect_with(
        &mut self,
        mut config: ChatConnectConfig,
        scene: Arc<Mutex<StudioState>>,
        run: impl FnOnce(&ChatConnectConfig, &mut Session) -> StudioResult<()> + Send + 'static,
    ) -> StudioResult<ChatStatus> {
        self.disconnect();
        config.validate()?;
        self.launch(config, scene, run)
    }

    pub(crate) fn connect_oauth(
        &mut self,
        mut config: ChatConnectConfig,
        scene: Arc<Mutex<StudioState>>,
        oauth: Arc<OAuthManager>,
        generation: u64,
    ) -> StudioResult<ChatStatus> {
        self.disconnect();
        // Target comes from the validated account, never from an IPC request.
        if let Some(endpoint) = &mut config.endpoint_override {
            *endpoint = loopback_endpoint(config.platform, endpoint)
                .ok_or("OAUTH_CLIENT_INVALID: invalid chat endpoint")?;
        }
        self.launch(config, scene, move |config, session| {
            if config.platform == ChatPlatform::Twitch {
                session.twitch_account = Some((oauth, generation));
                return twitch(config, session)
                    .map_err(|_| "OAUTH_API_NETWORK: chat disconnected".into());
            }
            let get =
                |path: &str, query: &[(&str, &str)]| oauth.youtube_chat(generation, path, query);
            let broadcasts = get(
                "/youtube/v3/liveBroadcasts",
                &[
                    ("part", "snippet"),
                    ("broadcastStatus", "active"),
                    ("broadcastType", "all"),
                    ("maxResults", "5"),
                ],
            )?;
            let id = broadcasts
                .pointer("/items/0/snippet/liveChatId")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .ok_or("OAUTH_NO_BROADCAST: no active chat")?;
            poll_messages(session, crate::oauth::API_RESPONSE, |token| {
                let mut query = vec![("liveChatId", id), ("part", "snippet,authorDetails")];
                if let Some(token) = token {
                    query.push(("pageToken", token));
                }
                get("/youtube/v3/liveChat/messages", &query)
            })
        })
        .map_err(|_| "OAUTH_TASK: chat worker failed".into())
    }

    fn launch(
        &mut self,
        config: ChatConnectConfig,
        scene: Arc<Mutex<StudioState>>,
        run: impl FnOnce(&ChatConnectConfig, &mut Session) -> StudioResult<()> + Send + 'static,
    ) -> StudioResult<ChatStatus> {
        let status = Arc::new(Mutex::new(ChatStatus {
            platform: Some(config.platform),
            target: Some(config.target.clone()),
            ..Default::default()
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let mut session = Session {
            scene,
            status: status.clone(),
            stop: stop.clone(),
            twitch_account: None,
            seen: HashSet::new(),
            recent: VecDeque::new(),
        };
        let handle = thread::Builder::new()
            .name("studio-chat".into())
            .spawn(move || {
                if session.stopped() {
                    return;
                }
                let result = run(&config, &mut session);
                let mut status = lock(&session.status);
                status.connected = false;
                if !session.stopped() {
                    status.last_error = result.err();
                }
            })
            .map_err(err)?;
        self.status = status;
        self.worker = Some((stop, handle));
        Ok(self.status())
    }

    pub(crate) fn status(&self) -> ChatStatus {
        lock(&self.status).clone()
    }

    pub(crate) fn disconnect(&mut self) -> ChatStatus {
        if let Some((stop, handle)) = self.worker.take() {
            stop.store(true, Ordering::Release);
            handle.thread().unpark();
            if handle.join().is_err() {
                let mut status = lock(&self.status);
                status.connected = false;
                status.last_error = Some("Chat worker failed".into());
            }
        }
        self.status()
    }
}

impl Drop for ChatManager {
    fn drop(&mut self) {
        self.disconnect();
    }
}

struct Session {
    twitch_account: Option<(Arc<OAuthManager>, u64)>,
    scene: Arc<Mutex<StudioState>>,
    status: Arc<Mutex<ChatStatus>>,
    stop: Arc<AtomicBool>,
    seen: HashSet<String>,
    recent: VecDeque<String>,
}

impl Session {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    fn push(&mut self, item: CommentItem) {
        // Cover overlapping pages even after older comments leave the project.
        if self.stopped() || !self.seen.insert(item.id.clone()) {
            return;
        }
        self.recent.push_back(item.id.clone());
        if self.recent.len() > 4096 {
            if let Some(old) = self.recent.pop_front() {
                self.seen.remove(&old);
            }
        }
        let mut scene = lock(&self.scene);
        if scene.add_comment(item).is_err() {
            return;
        }
        let comments = &mut scene.project.comments;
        let mut excess = comments.len().saturating_sub(200);
        if excess > 0 {
            comments.retain(|item| {
                if !item.pinned && excess > 0 {
                    excess -= 1;
                    false
                } else {
                    true
                }
            });
        }
        lock(&self.status).received_count += 1;
    }
}

fn comment(platform: &str, id: &str, author: &str, message: &str) -> Option<CommentItem> {
    let clean = |s: &str| {
        s.chars()
            .filter(|c| !c.is_control())
            .take(500)
            .collect::<String>()
    };
    let mut item = CommentItem::new(id, clean(author), clean(message));
    if id.is_empty()
        || id.len() > 512
        || id.chars().any(char::is_control)
        || item.message.trim().is_empty()
    {
        return None;
    }
    item.platform = platform.into();
    Some(item)
}

fn unescape(value: &str) -> String {
    let mut chars = value.chars();
    let mut result = String::new();
    while let Some(c) = chars.next() {
        result.push(if c == '\\' {
            match chars.next() {
                Some('s') => ' ',
                Some(':') => ';',
                Some('r') => '\r',
                Some('n') => '\n',
                Some(other) => other,
                None => break,
            }
        } else {
            c
        });
    }
    result
}

fn privmsg(line: &str, channel: &str, fallback_id: &str) -> Option<CommentItem> {
    let (tags, line) = match line.strip_prefix('@') {
        Some(rest) => rest.split_once(' ')?,
        None => ("", line),
    };
    let (prefix, command) = line.strip_prefix(':')?.split_once(' ')?;
    let (target, message) = command.strip_prefix("PRIVMSG #")?.split_once(" :")?;
    if !target.eq_ignore_ascii_case(channel) {
        return None;
    }
    let mut author = prefix.split('!').next()?.to_owned();
    let mut id = fallback_id;
    for tag in tags.split(';') {
        match tag.split_once('=') {
            Some(("display-name", name)) if !name.is_empty() => author = unescape(name),
            Some(("id", value)) if !value.is_empty() => id = value,
            _ => {}
        }
    }
    comment("Twitch", id, &author, message)
}

fn twitch(config: &ChatConnectConfig, session: &mut Session) -> io::Result<()> {
    let endpoint = config
        .endpoint_override
        .as_deref()
        .unwrap_or("irc.chat.twitch.tv:6667");
    let mut connection = Err(io::Error::other("No Twitch IRC address"));
    for addr in endpoint.to_socket_addrs()? {
        if session.stopped() {
            return Ok(());
        }
        connection = TcpStream::connect_timeout(&addr, Duration::from_secs(3));
        if connection.is_ok() {
            break;
        }
    }
    let stream = connection?;
    let timeout = Some(Duration::from_millis(500));
    stream.set_read_timeout(timeout)?;
    stream.set_write_timeout(timeout)?;
    run_irc(stream, config, session)
}

fn run_irc(
    mut stream: impl Read + Write,
    config: &ChatConnectConfig,
    session: &mut Session,
) -> io::Result<()> {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    write!(
        stream,
        "CAP REQ :twitch.tv/tags\r\nNICK justinfan{}\r\nJOIN #{}\r\n",
        nonce % 90000 + 10000,
        config.target
    )?;
    lock(&session.status).connected = true;
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    let mut sequence = 0u64;
    while !session.stopped() {
        if let Some((oauth, generation)) = &session.twitch_account {
            if oauth.account(OAuthProvider::Twitch).map(|a| a.0) != Ok(*generation) {
                return Err(io::Error::other("Account disconnected"));
            }
        }
        // Preserve partial lines across socket timeouts, including split UTF-8.
        let remaining = 16384 - line.len();
        match reader
            .by_ref()
            .take(remaining as u64)
            .read_until(b'\n', &mut line)
        {
            Ok(0) => return Err(io::Error::other("Twitch IRC closed the connection")),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                continue
            }
            Err(e) => return Err(e),
            Ok(_) if !line.ends_with(b"\n") => {
                return Err(io::Error::other("Invalid Twitch IRC line"))
            }
            Ok(_) => {}
        }
        if let Ok(text) = std::str::from_utf8(&line) {
            let text = text.trim_end_matches(['\r', '\n']);
            if let Some(payload) = text.strip_prefix("PING :") {
                if !payload.chars().any(char::is_control) {
                    write!(reader.get_mut(), "PONG :{payload}\r\n")?;
                }
            } else {
                sequence += 1;
                if let Some(item) =
                    privmsg(text, &config.target, &format!("twitch-{nonce}-{sequence}"))
                {
                    session.push(item);
                }
            }
        }
        line.clear();
    }
    Ok(())
}

fn parse_response(result: Result<ureq::Response, ureq::Error>) -> StudioResult<Value> {
    // Transport errors can include the entire URL, including the API key.
    let response = result.map_err(|e| match e {
        ureq::Error::Status(code, _) => format!("YouTube HTTP {code}"),
        ureq::Error::Transport(_) => "YouTube network request failed".into(),
    })?;
    if response.status() != 200 {
        return Err(format!("YouTube HTTP {}", response.status()));
    }
    serde_json::from_reader(response.into_reader().take(8 * 1024 * 1024))
        .map_err(|_| "Invalid YouTube response".into())
}

fn youtube(
    config: &ChatConnectConfig,
    session: &mut Session,
    fetch: impl Fn(ureq::Request) -> StudioResult<Value>,
) -> StudioResult<()> {
    let origin = config
        .endpoint_override
        .as_deref()
        .unwrap_or("https://www.googleapis.com");
    let base = format!("{origin}/youtube/v3");
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout_connect(Duration::from_secs(3))
        .timeout(Duration::from_secs(5))
        .build();
    let key = config.api_key.as_deref().unwrap_or_default();
    let chat_id = if config.target.len() <= 20 {
        let videos = fetch(
            agent
                .get(&format!("{base}/videos"))
                .query("part", "liveStreamingDetails")
                .query("id", &config.target)
                .query("key", key),
        )?;
        videos
            .pointer("/items/0/liveStreamingDetails/activeLiveChatId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or("No active YouTube live chat")?
            .to_owned()
    } else {
        config.target.clone()
    };

    poll_messages(session, "Invalid YouTube messages page", |token| {
        let mut request = agent
            .get(&format!("{base}/liveChat/messages"))
            .query("liveChatId", &chat_id)
            .query("part", "snippet,authorDetails")
            .query("key", key);
        if let Some(value) = token {
            request = request.query("pageToken", value);
        }
        fetch(request)
    })
}

fn poll_messages(
    session: &mut Session,
    invalid: &str,
    fetch: impl Fn(Option<&str>) -> StudioResult<Value>,
) -> StudioResult<()> {
    let mut token: Option<String> = None;
    while !session.stopped() {
        let page = fetch(token.as_deref())?;
        let items = page["items"].as_array().ok_or(invalid)?;
        lock(&session.status).connected = true;
        for row in items {
            let (Some(id), Some(author), Some(message)) = (
                row["id"].as_str(),
                row["authorDetails"]["displayName"].as_str(),
                row["snippet"]["displayMessage"].as_str(),
            ) else {
                continue;
            };
            if let Some(item) = comment("YouTube", id, author, message) {
                session.push(item);
            }
        }
        token = page["nextPageToken"].as_str().map(str::to_owned);
        let millis = page["pollingIntervalMillis"]
            .as_u64()
            .unwrap_or(5000)
            .clamp(1000, 15000);
        let deadline = Instant::now() + Duration::from_millis(millis);
        while !session.stopped() && Instant::now() < deadline {
            thread::park_timeout(
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(200)),
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::StudioEngine;
    use serde_json::json;
    use std::net::TcpListener;

    fn config(platform: ChatPlatform, target: &str) -> ChatConnectConfig {
        ChatConnectConfig {
            platform,
            target: target.into(),
            api_key: None,
            endpoint_override: None,
        }
    }

    #[test]
    fn validates_config_and_js_names() {
        let mut cfg: ChatConnectConfig = serde_json::from_value(json!({
            "platform":"youtube", "target":" abc-D_123 ", "apiKey":" key "
        }))
        .expect("JS config");
        cfg.validate().expect("valid video");
        assert_eq!(cfg.target, "abc-D_123");
        assert_eq!(cfg.api_key.as_deref(), Some("key"));
        for target in [
            "",
            "ab",
            "abc\0",
            "a b",
            "abc?key=x",
            "abc&x",
            "foo/bar",
            &"a".repeat(129),
        ] {
            cfg.target = target.into();
            assert!(cfg.validate().is_err());
        }
        cfg.target = "abc".into();
        for key in [None, Some(" "), Some("key\r\n")] {
            cfg.api_key = key.map(str::to_owned);
            assert!(cfg.validate().is_err());
        }
        for channel in [
            "",
            " # ",
            "##test",
            "a b",
            "abc\r\nJOIN #other",
            "ok\n",
            "x-y",
            &"a".repeat(33),
        ] {
            assert!(config(ChatPlatform::Twitch, channel).validate().is_err());
        }
        let status = json!(ChatStatus::default());
        assert_eq!(status["receivedCount"], 0);
        assert!(status.get("lastError").is_some());
    }

    #[test]
    fn accepts_only_loopback_authorities() {
        for endpoint in ["localhost:80", "127.0.0.1:123", "[::1]:123"] {
            assert!(loopback_endpoint(ChatPlatform::Twitch, endpoint).is_some());
            assert!(
                loopback_endpoint(ChatPlatform::YouTube, &format!("http://{endpoint}/")).is_some()
            );
        }
        for endpoint in [
            "127.0.0.1:80@outside:80",
            "localhost.example:80",
            "localhost:0",
            "localhost:80/path",
            "192.168.0.1:80",
            "localhost:80\r\n",
            "[::2]:80",
        ] {
            assert!(loopback_endpoint(ChatPlatform::Twitch, endpoint).is_none());
            assert!(
                loopback_endpoint(ChatPlatform::YouTube, &format!("https://{endpoint}")).is_none()
            );
        }
        assert!(loopback_endpoint(ChatPlatform::YouTube, "file://localhost:80").is_none());
        assert!(loopback_endpoint(ChatPlatform::Twitch, "http://localhost:80").is_none());
    }

    #[test]
    fn parses_tags_nick_unicode_and_controls() {
        assert_eq!(unescape(r"a\sb\:\\\r\n"), "a b;\\\r\n");
        let item = privmsg(
            r"@badge=x;id=xyz;display-name=花\s子\:\\\r\n :nick!u@h PRIVMSG #room :こんばんは 🌙",
            "room",
            "fallback",
        )
        .expect("tagged message");
        assert_eq!(item.id, "xyz");
        assert_eq!(item.author, "花 子;\\");
        assert_eq!(item.message, "こんばんは 🌙");
        let plain = privmsg(
            &format!(":bob!u@h PRIVMSG #room :\0{}\t", "🎤".repeat(501)),
            "room",
            "fallback",
        )
        .expect("plain message");
        assert_eq!(plain.author, "bob");
        assert_eq!(plain.id, "fallback");
        assert_eq!(plain.message, "🎤".repeat(500));
        for line in [
            ":nick PRIVMSG #other :hello",
            ":nick NOTICE #room :foo",
            "PING :test",
            "@bad",
        ] {
            assert!(privmsg(line, "room", "x").is_none());
        }
    }

    const TIMEOUT: Duration = Duration::from_secs(6);

    trait Socket: Read + Write {}
    impl<T: Read + Write> Socket for T {}
    type Peer = BufReader<Box<dyn Socket>>;

    use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};

    enum Server {
        Tcp(TcpListener),
        Pair(Receiver<Pipe>),
    }

    // Some test sandboxes deny bind even for loopback. Run the same server
    // scripts over two in-memory byte channels in that case.
    struct Pipe {
        tx: Sender<u8>,
        rx: Receiver<u8>,
        timeout: Duration,
    }

    impl Read for Pipe {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let Some(first) = buf.first_mut() else {
                return Ok(0);
            };
            match self.rx.recv_timeout(self.timeout) {
                Ok(byte) => *first = byte,
                Err(RecvTimeoutError::Timeout) => return Err(io::ErrorKind::TimedOut.into()),
                Err(RecvTimeoutError::Disconnected) => return Ok(0),
            }
            let mut count = 1;
            for (slot, byte) in buf[1..].iter_mut().zip(self.rx.try_iter()) {
                *slot = byte;
                count += 1;
            }
            Ok(count)
        }
    }

    impl Write for Pipe {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            for byte in buf {
                self.tx.send(*byte).map_err(|_| io::ErrorKind::BrokenPipe)?;
            }
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn paired_server(engine: &StudioEngine, cfg: ChatConnectConfig) -> Server {
        let (tx, rx) = channel();
        let open = move || -> io::Result<Pipe> {
            let (to_server, from_client) = channel();
            let (to_client, from_server) = channel();
            tx.send(Pipe {
                tx: to_client,
                rx: from_client,
                timeout: TIMEOUT,
            })
            .map_err(|_| io::ErrorKind::BrokenPipe)?;
            Ok(Pipe {
                tx: to_server,
                rx: from_server,
                timeout: TIMEOUT,
            })
        };
        lock(&engine.chat)
            .connect_with(
                cfg,
                engine.scene.clone(),
                move |config, session| match config.platform {
                    ChatPlatform::Twitch => {
                        let mut stream = open().map_err(err)?;
                        stream.timeout = Duration::from_millis(500);
                        run_irc(stream, config, session).map_err(err)
                    }
                    ChatPlatform::YouTube => youtube(config, session, |request| {
                        let mut stream = open().map_err(err)?;
                        let path = request
                            .url()
                            .strip_prefix("http://127.0.0.1:1")
                            .expect("mock origin");
                        write!(stream, "{} {path} HTTP/1.1\r\n\r\n", request.method())
                            .map_err(err)?;
                        let mut response = String::new();
                        stream.read_to_string(&mut response).map_err(err)?;
                        parse_response(response.parse())
                    }),
                },
            )
            .expect("start paired chat");
        Server::Pair(rx)
    }

    fn start(engine: &StudioEngine, mut cfg: ChatConnectConfig) -> Server {
        let server = match TcpListener::bind("127.0.0.1:0") {
            Ok(listener) => listener,
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                cfg.endpoint_override = Some(match cfg.platform {
                    ChatPlatform::Twitch => "127.0.0.1:1".into(),
                    ChatPlatform::YouTube => "http://127.0.0.1:1".into(),
                });
                return paired_server(engine, cfg);
            }
            Err(e) => panic!("bind mock: {e}"),
        };
        server.set_nonblocking(true).expect("nonblocking accept");
        let addr = server.local_addr().expect("mock address");
        cfg.endpoint_override = Some(match cfg.platform {
            ChatPlatform::Twitch => addr.to_string(),
            ChatPlatform::YouTube => format!("http://{addr}"),
        });
        engine.connect_chat(cfg).expect("start chat");
        Server::Tcp(server)
    }

    fn accept(server: &Server) -> Peer {
        let server = match server {
            Server::Tcp(listener) => listener,
            Server::Pair(rx) => {
                return BufReader::new(Box::new(rx.recv_timeout(TIMEOUT).expect("paired socket")))
            }
        };
        let deadline = Instant::now() + TIMEOUT;
        loop {
            match server.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false).expect("blocking socket");
                    stream
                        .set_read_timeout(Some(TIMEOUT))
                        .expect("read timeout");
                    stream
                        .set_write_timeout(Some(TIMEOUT))
                        .expect("write timeout");
                    return BufReader::new(Box::new(stream));
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(5))
                }
                Err(e) => panic!("mock accept: {e}"),
            }
        }
    }

    fn line(reader: &mut Peer) -> String {
        let mut value = String::new();
        assert!(reader.read_line(&mut value).expect("mock read") > 0);
        value
    }

    fn wait(engine: &StudioEngine, done: impl Fn(&ChatStatus) -> bool) -> ChatStatus {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let status = engine.get_chat_status();
            if done(&status) {
                return status;
            }
            assert!(Instant::now() < deadline, "timed out: {status:?}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn irc(server: &Server) -> Peer {
        let mut socket = accept(server);
        assert_eq!(line(&mut socket), "CAP REQ :twitch.tv/tags\r\n");
        let nick = line(&mut socket);
        let digits = nick
            .trim_end()
            .strip_prefix("NICK justinfan")
            .expect("anonymous nick");
        assert!(!digits.is_empty() && digits.bytes().all(|c| c.is_ascii_digit()));
        assert_eq!(line(&mut socket), "JOIN #room\r\n");
        socket
    }

    #[test]
    fn twitch_ping_messages_retention_and_disconnect() {
        let engine = StudioEngine::new();
        engine.apply_preset(flat_core::PresetKind::GameStream).unwrap();
        let server = start(&engine, config(ChatPlatform::Twitch, " #RoOm "));
        let mut socket = irc(&server);
        let mut batch = String::new();
        for id in (0..205).chain([0, 204]) {
            batch.push_str(&format!(
                "@id=m{id} :nick!u@h PRIVMSG #room :こんにちは{id}\r\n"
            ));
        }
        batch.push_str("PING :tmi.twitch.tv\r\n");
        socket
            .get_mut()
            .write_all(batch.as_bytes())
            .expect("send IRC");
        assert_eq!(line(&mut socket), "PONG :tmi.twitch.tv\r\n");
        let status = engine.get_chat_status();
        assert!(status.connected);
        assert_eq!(status.target.as_deref(), Some("room"));
        assert_eq!(status.received_count, 205);
        let comments = engine.get_project().comments;
        assert_eq!(comments.len(), 200);
        assert!(comments[0].pinned);
        assert_eq!(comments[1].id, "m6");
        assert_eq!(comments[199].message, "こんにちは204");
        assert_eq!(comments[199].platform, "Twitch");
        assert!(!comments[199].pinned);
        let before = Instant::now();
        let status = engine.disconnect_chat();
        assert!(before.elapsed() < Duration::from_secs(3));
        assert!(!status.connected && status.last_error.is_none());
        assert_eq!(socket.read(&mut [0]).expect("IRC EOF"), 0);
    }

    #[test]
    fn reconnect_and_drop_join_workers() {
        let engine = StudioEngine::new();
        let first = start(&engine, config(ChatPlatform::Twitch, "room"));
        let mut old = irc(&first);
        let second = start(&engine, config(ChatPlatform::Twitch, "room"));
        assert_eq!(old.read(&mut [0]).expect("replaced"), 0);
        let mut current = irc(&second);
        let scene = Arc::downgrade(&engine.scene);
        drop(engine);
        assert_eq!(current.read(&mut [0]).expect("dropped"), 0);
        assert!(scene.upgrade().is_none());
    }

    fn respond(server: &Server, status: &str, body: Value) -> String {
        let mut socket = accept(server);
        let request = line(&mut socket);
        while line(&mut socket) != "\r\n" {}
        let body = body.to_string();
        write!(socket.get_mut(),"HTTP/1.1 {status}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",body.len()).expect("mock response");
        request
    }

    #[test]
    fn youtube_resolves_paginates_deduplicates_and_interrupts_sleep() {
        let engine = StudioEngine::new();
        let mut cfg = config(ChatPlatform::YouTube, "abcdefghijk");
        cfg.api_key = Some(" A&B ".into());
        let server = start(&engine, cfg);
        let video = respond(
            &server,
            "200 OK",
            json!({"items":[{"liveStreamingDetails":{"activeLiveChatId":"chat+id"}}]}),
        );
        assert_eq!(video,"GET /youtube/v3/videos?part=liveStreamingDetails&id=abcdefghijk&key=A%26B HTTP/1.1\r\n");
        let row = |id: &str| json!({"id":id,"authorDetails":{"displayName":"太郎"},"snippet":{"displayMessage":"やあ🌟"}});
        let first = respond(
            &server,
            "200 OK",
            json!({"items":[row("one"),{}],"nextPageToken":"a&b","pollingIntervalMillis":1}),
        );
        assert_eq!(first,"GET /youtube/v3/liveChat/messages?liveChatId=chat%2Bid&part=snippet%2CauthorDetails&key=A%26B HTTP/1.1\r\n");
        let before = Instant::now();
        let second = respond(
            &server,
            "200 OK",
            json!({"items":[row("one"),row("two")],"pollingIntervalMillis":60000}),
        );
        assert!(before.elapsed() >= Duration::from_millis(900));
        assert!(second.contains("&pageToken=a%26b "));
        assert!(wait(&engine, |s| s.received_count == 2).connected);
        let before = Instant::now();
        let status = engine.disconnect_chat();
        assert!(before.elapsed() < Duration::from_secs(3));
        assert!(!status.connected && status.last_error.is_none());
        let comments: Vec<_> = engine
            .get_project()
            .comments
            .into_iter()
            .filter(|c| c.platform == "YouTube")
            .collect();
        assert_eq!(comments.len(), 2);
        assert_eq!(comments[0].id, "one");
        assert_eq!(comments[1].id, "two");
        assert_eq!(comments[1].author, "太郎");
        assert_eq!(comments[1].message, "やあ🌟");
    }

    #[test]
    fn direct_chat_http_failure_is_redacted() {
        let engine = StudioEngine::new();
        let mut cfg = config(ChatPlatform::YouTube, "long-live-chat-id-123456");
        cfg.api_key = Some("secret".into());
        let server = start(&engine, cfg);
        let request = respond(&server, "403 Forbidden", json!({"error":"secret"}));
        assert!(request
            .starts_with("GET /youtube/v3/liveChat/messages?liveChatId=long-live-chat-id-123456&"));
        let status = wait(&engine, |s| s.last_error.is_some());
        assert!(!status.connected);
        assert_eq!(status.last_error.as_deref(), Some("YouTube HTTP 403"));
        assert_eq!(engine.disconnect_chat().received_count, 0);
    }
}
