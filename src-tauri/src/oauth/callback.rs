use super::*;
use std::{
    io::{self, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    thread,
    time::Instant,
};
const START: &str = "OAUTH_START: cannot start login";
const BROWSER: &str = "OAUTH_BROWSER: cannot open browser";
const FAILED: &str = "OAUTH_CALLBACK_FAILED: callback failed";
pub(super) fn open(url: &str) -> StudioResult<()> {
    let (command, args) = updater::browser_command(std::env::consts::OS, url)?;
    updater::launch_browser(command, args)
}

fn encode(value: &str) -> String {
    let mut out = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char)
        } else {
            out.push_str(&format!("%{b:02X}"))
        }
    }
    out
}
pub(super) struct Flow {
    listener: TcpListener,
    port: u16,
    provider: OAuthProvider,
    client: Client,
    state: String,
    verifier: String,
    redirect: String,
}
impl OAuthManager {
    pub fn begin_login(&self, p: OAuthProvider) -> StudioResult<OAuthStatus> {
        let mut worker = lock(&self.lifecycle);
        let core = self.core.clone();
        if lock(&core.store).is_none() {
            return Err(STORE.into());
        }
        let client = {
            let state = lock(&core.state);
            if state.pending.is_some() {
                return Err("OAUTH_BUSY: login in progress".into());
            }
            let a = state
                .credentials
                .accounts
                .get(&p)
                .ok_or("OAUTH_CLIENT_REQUIRED: configure client first")?;
            if a.session.is_some() {
                return Err("OAUTH_ALREADY_CONNECTED: already connected".into());
            }
            a.client.clone()
        };
        if p == Twitch && client.redirect_port.is_none() {
            return Err(INVALID.into());
        }
        if let Some(old) = worker.take() {
            let _ = old.join();
        }
        let generate =
            || (core.hooks.generate)().map_err(|_| "OAUTH_RNG: random generation failed");
        let verifier = generate()?;
        let state = generate()?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, client.redirect_port.unwrap_or(0)))
            .map_err(|_| START)?;
        listener.set_nonblocking(true).map_err(|_| START)?;
        let port = listener.local_addr().map_err(|_| START)?.port();
        let e = core.endpoints(p);
        let redirect = format!("http://{}:{port}", e.redirect_host);
        let mut url = format!(
            "{}?client_id={}&redirect_uri={}&response_type=code&scope={}&state={}\
             &code_challenge={}&code_challenge_method=S256",
            e.authorize,
            encode(&client.client_id),
            encode(&redirect),
            encode(&e.scope),
            encode(&state),
            pkce_challenge(&verifier),
        );
        if p == Youtube {
            url.push_str("&access_type=offline&prompt=consent")
        }
        if !url.starts_with(&format!("{}?", e.authorize)) || !graphic(&url, 2048) {
            return Err(BROWSER.into());
        }
        (core.hooks.open_browser)(&url).map_err(|_| BROWSER)?;
        let flow = Flow {
            listener,
            port,
            provider: p,
            client,
            state,
            verifier,
            redirect,
        };
        let _writer = lock(&self.core.store);
        let mut current = lock(&self.core.state);
        *worker = Some(
            thread::Builder::new()
                .name("studio-oauth".into())
                .spawn(move || flow.run(core))
                .map_err(|_| START)?,
        );
        current.pending = Some(p);
        current.errors[p as usize] = None;
        current.revision += 1;
        Ok(current.status())
    }
}
impl Flow {
    fn run(self, core: Arc<Core>) {
        let code = self.wait(&core);
        drop(self.listener);
        let p = self.provider;
        let result = code
            .and_then(|code| core.exchange(p, &self.client, &code, &self.redirect, &self.verifier));
        if let Err(error) = result {
            let _ = core.finish(p, Err(error));
        }
    }
    fn wait(&self, core: &Core) -> StudioResult<String> {
        let deadline = Instant::now() + core.hooks.callback_timeout;
        let active = || lock(&core.state).pending == Some(self.provider);
        let mut count = 0;
        while Instant::now() < deadline {
            if !active() {
                return Err(CANCELLED.into());
            }
            match self.listener.accept() {
                Ok((mut socket, peer)) => {
                    count += 1;
                    if socket.set_nonblocking(false).is_ok() && peer.ip().is_loopback() {
                        let end = deadline.min(Instant::now() + core.hooks.io_timeout);
                        let request = read(&mut socket, end, active);
                        if !active() {
                            return Err(CANCELLED.into());
                        }
                        let result = request.and_then(|(head, has_body)| {
                            parse(&head, has_body, self.port, &self.state)
                        });
                        reply(&mut socket, result.as_ref().err().copied());
                        if let Ok(code) = result {
                            return code.ok_or_else(|| "OAUTH_DENIED: authorization denied".into());
                        }
                    }
                    if count >= 32 {
                        return Err(FAILED.into());
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::park_timeout(Duration::from_millis(10))
                }
                Err(_) => return Err(FAILED.into()),
            }
        }
        Err("OAUTH_TIMEOUT: login timed out".into())
    }
}

type Failure = (u16, &'static str);
const BAD: Failure = (400, "bad_request");
const FORBIDDEN: Failure = (403, "forbidden");
const TIMEOUT: Failure = (408, "timeout");
fn read(
    socket: &mut TcpStream,
    end: Instant,
    active: impl Fn() -> bool,
) -> Result<(String, bool), Failure> {
    const LIMIT: usize = 8192;
    const TOO_LARGE: Failure = (431, "header_too_large");
    let mut bytes = [0; LIMIT + 1];
    let mut used = 0usize;
    loop {
        let remaining = end.saturating_duration_since(Instant::now());
        if !active() || remaining.is_zero() {
            return Err(TIMEOUT);
        }
        socket
            .set_read_timeout(Some(remaining.min(Duration::from_millis(50))))
            .map_err(|_| TIMEOUT)?;
        let start = used.saturating_sub(3);
        match socket.read(&mut bytes[used..]) {
            Ok(0) => return Err(BAD),
            Ok(n) => used += n,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::Interrupted
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                ) =>
            {
                continue
            }
            Err(_) => return Err(TIMEOUT),
        }
        if Instant::now() >= end {
            return Err(TIMEOUT);
        }
        if let Some(offset) = bytes[start..used].windows(4).position(|w| w == b"\r\n\r\n") {
            let size = start + offset + 4;
            if size > LIMIT {
                return Err(TOO_LARGE);
            }
            let head = String::from_utf8(bytes[..size - 4].to_vec()).map_err(|_| BAD)?;
            return Ok((head, used > size));
        }
        if used > LIMIT {
            return Err(TOO_LARGE);
        }
    }
}
fn decode(value: &str) -> Result<String, Failure> {
    let mut out = Vec::new();
    let mut bytes = value.bytes();
    while let Some(b) = bytes.next() {
        out.push(match b {
            b'%' => {
                let mut hex = || (bytes.next().ok_or(BAD)? as char).to_digit(16).ok_or(BAD);
                (hex()? * 16 + hex()?) as u8
            }
            b'+' => b' ',
            _ => b,
        })
    }
    String::from_utf8(out).map_err(|_| BAD)
}
fn parse(head: &str, has_body: bool, port: u16, state: &str) -> Result<Option<String>, Failure> {
    let mut lines = head.split("\r\n");
    let mut line = lines.next().ok_or(BAD)?.split(' ');
    if line.next() != Some("GET") {
        return Err((405, "method_not_allowed"));
    }
    let target = line.next().ok_or(BAD)?;
    if !graphic(target, 8192)
        || target.contains('#')
        || line.next() != Some("HTTP/1.1")
        || line.next().is_some()
    {
        return Err(BAD);
    }
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if path != "/" {
        return Err((404, "not_found"));
    }
    let mut host = None;
    let mut origin = false;
    let mut invalid_body = has_body;
    let mut length = false;
    for header in lines {
        let (name, value) = header.split_once(':').ok_or(BAD)?;
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
            || value.contains(['\r', '\n', '\0'])
        {
            return Err(BAD);
        }
        let value = value.trim_matches([' ', '\t']);
        match name.to_ascii_lowercase().as_str() {
            "host" => {
                if host.replace(value).is_some() {
                    return Err(BAD);
                }
            }
            "origin" => origin = true,
            "transfer-encoding" => invalid_body = true,
            "content-length" => {
                invalid_body |= length || value != "0";
                length = true
            }
            _ => {}
        }
    }
    let host = host.ok_or(FORBIDDEN)?;
    if origin || host != format!("127.0.0.1:{port}") && host != format!("localhost:{port}") {
        return Err(FORBIDDEN);
    }
    if invalid_body {
        return Err(BAD);
    }
    let mut params = std::collections::HashMap::new();
    for pair in query.split('&') {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        let name = decode(name)?;
        if matches!(name.as_str(), "state" | "code" | "error")
            && params.insert(name, value).is_some()
        {
            return Err(BAD);
        }
    }
    if !signaling::matches_token(state, &decode(params.get("state").ok_or(BAD)?)?) {
        return Err(BAD);
    }
    match (params.get("code"), params.contains_key("error")) {
        (None, true) => Ok(None),
        (Some(raw), false) => {
            let code = decode(raw)?;
            if !graphic(&code, 2048) {
                return Err(BAD);
            }
            Ok(Some(code))
        }
        _ => Err(BAD),
    }
}
fn reply(socket: &mut TcpStream, failure: Option<Failure>) {
    let (status, kind, body) = match failure {
        Some((code, error)) => (code, "application/json", format!("{{\"error\":\"{error}\"}}")),
        None => (
            200,
            "text/html; charset=utf-8",
            "<!doctype html><title>Flat Stream</title>Return to Flat Stream. You can close this tab.".into(),
        ),
    };
    let reason = if status == 200 { "OK" } else { "Error" };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\
         Connection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n\
         Referrer-Policy: no-referrer\r\nX-Frame-Options: DENY\r\n\
         Content-Security-Policy: default-src 'none'\r\n\r\n{body}",
        body.len()
    );
    let _ = socket.set_write_timeout(Some(Duration::from_millis(100)));
    let _ = socket.write_all(response.as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_once_and_reject_ambiguous_callbacks() {
        let request = |q: &str| {
            parse(
                &format!("GET /?{q} HTTP/1.1\r\nHost: localhost:4455"),
                false,
                4455,
                "s",
            )
        };
        assert_eq!(
            request("state=%73&code=a%2Bb%252F"),
            Ok(Some("a+b%2F".into()))
        );
        for q in [
            "state=s&code=abc&%63ode=def",
            "state=s&code=a&error=denied",
            "state=s&code=%00",
            "state=s&code=abc%",
            "state=s&code=%FF",
            "state=s&code=abc+def",
            "state=s&code=%E3%81%82",
        ] {
            assert_eq!(request(q), Err(BAD));
        }
    }

    fn with_login(test: impl FnOnce(&OAuthManager, u16, &str)) {
        let dir = tempfile::tempdir().unwrap();
        let mut hooks = OAuthHooks::loopback(dir.path().to_owned(), "http://127.0.0.1:1");
        let (tx, rx) = std::sync::mpsc::channel();
        hooks.open_browser = Arc::new(move |url| {
            tx.send(url.to_owned()).unwrap();
            Ok(())
        });
        let manager = OAuthManager::with_hooks(hooks).unwrap();
        manager
            .set_client(OAuthClientRequest {
                provider: Youtube,
                client_id: "client".into(),
                client_secret: None,
                redirect_port: None,
            })
            .unwrap();
        manager.begin_login(Youtube).unwrap();
        let url = rx.recv().unwrap();
        let param = |name: &str| {
            url.split('&')
                .find_map(|part| part.strip_prefix(name))
                .unwrap()
        };
        let redirect = decode(param("redirect_uri=")).unwrap();
        let port = redirect.rsplit_once(':').unwrap().1.parse().unwrap();
        let target = format!("/?state={}&code=test", param("state="));
        test(&manager, port, &target);
    }

    fn request(port: u16, delay: Duration, raw: &str) -> String {
        let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        thread::sleep(delay);
        socket.write_all(raw.as_bytes()).unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).unwrap();
        response
    }

    #[test]
    fn callback_delayed_send_and_half_open_cancel_are_prompt() {
        with_login(|_, port, target| {
            let get = format!("GET {target} HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n");
            assert!(request(port, Duration::from_millis(150), &get).starts_with("HTTP/1.1 200 "));
        });
        with_login(|manager, port, _| {
            let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
            socket.write_all(b"GET / HTTP").unwrap();
            thread::sleep(Duration::from_millis(150));
            let start = Instant::now();
            manager.cancel_login();
            assert!(start.elapsed() < Duration::from_secs(1));
            assert_eq!(socket.read(&mut [0]).unwrap(), 0);
        });
    }

    #[test]
    fn callback_post_with_body_returns_405_and_tchar_header_is_accepted() {
        with_login(|_, port, target| {
            let post = format!(
                "POST {target} HTTP/1.1\r\nHost: localhost:{port}\r\nContent-Length: 4\r\n\r\nbody"
            );
            let response = request(port, Duration::ZERO, &post);
            assert!(response.starts_with("HTTP/1.1 405 "));
            assert!(response.contains("method_not_allowed"));
            let get = format!(
                "GET {target} HTTP/1.1\r\nHost: localhost:{port}\r\nX_Test: 1\r\nX.Dot: 2\r\n\r\n"
            );
            assert!(request(port, Duration::ZERO, &get).starts_with("HTTP/1.1 200 "));
        });
    }
}
