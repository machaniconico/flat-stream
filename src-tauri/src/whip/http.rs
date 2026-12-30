use flat_output::{
    whip::{WhipError::*, *},
    StreamUrl,
};
use std::{
    io::{self, Read},
    net::{SocketAddr, ToSocketAddrs},
    sync::{mpsc, Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};
use tauri::Url;

const LIMIT: usize = 256 * 1024;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WhipReferenceKind {
    PostRedirect,
    SessionResource,
}

fn wire(endpoint: &StreamUrl) -> Result<Url, WhipError> {
    Url::parse(&endpoint.whip_http_url().ok_or(InvalidEndpoint)?).map_err(|_| InvalidEndpoint)
}
pub fn resolve_whip_reference(
    original: &StreamUrl,
    current: &Url,
    value: &str,
    kind: WhipReferenceKind,
) -> Result<(Url, bool), WhipError> {
    let redirect = kind == WhipReferenceKind::PostRedirect;
    let bad = if redirect {
        RedirectRejected
    } else {
        UnsafeLocation
    };
    let value = value.trim_matches([' ', '\t']);
    if value.is_empty()
        || !flat_core::valid_whip_escapes(value, false)
        || value
            .bytes()
            .any(|b| !b.is_ascii_graphic() || b"\\#".contains(&b))
    {
        return Err(bad);
    }
    let first = value.split(['/', '?']).next().unwrap();
    let (scheme, reference) = if first.contains(':') {
        let (scheme, rest) = value.split_once(':').ok_or(bad.clone())?;
        if !rest.starts_with("//") {
            return Err(bad);
        }
        (scheme.to_ascii_lowercase(), rest)
    } else {
        (current.scheme().to_string(), value)
    };
    let plain = scheme == "http";
    if !plain && scheme != "https" || plain && current.scheme() == "https" {
        return Err(bad);
    }
    if let Some(rest) = reference.strip_prefix("//") {
        flat_core::whip_authority(rest.split(['/', '?']).next().unwrap(), plain)
            .ok_or(bad.clone())?;
    }
    let url = current.join(value).map_err(|_| bad.clone())?;
    let origin = wire(original).map_err(|_| bad.clone())?;
    if url.scheme() != scheme
        || url.port() == Some(0)
        || plain && !flat_core::is_whip_loopback_host(url.host_str().unwrap_or_default())
        || url == origin
        || &url == current
        || original.reflects_bearer(url.as_str())
        || original.reflects_bearer(value)
    {
        return Err(bad);
    }
    if redirect
        && flat_core::normalize_whip_endpoint(&url.as_str().replacen("http", "whip", 1)).is_none()
    {
        return Err(bad);
    }
    let same = origin.origin() == url.origin();
    Ok((url, same))
}

// DNS workers never own an HTTP request or any of its credentials.
type Lookup = (String, mpsc::Sender<io::Result<Vec<SocketAddr>>>);
static DNS: LazyLock<mpsc::SyncSender<Lookup>> = LazyLock::new(|| {
    let (tx, rx) = mpsc::sync_channel::<Lookup>(8);
    let rx = Arc::new(Mutex::new(rx));
    for _ in 0..4 {
        let rx = rx.clone();
        std::thread::spawn(move || loop {
            let Ok((name, reply)) = rx.lock().unwrap().recv() else {
                break;
            };
            let _ = reply.send(name.to_socket_addrs().map(Iterator::collect));
        });
    }
    tx
});
fn request(
    method: &str,
    url: &Url,
    token: Option<&str>,
    body: Option<&str>,
    deadline: Instant,
) -> Result<ureq::Response, WhipError> {
    let timeout = deadline
        .checked_duration_since(Instant::now())
        .ok_or(Timeout)?;
    let plain = url.scheme() == "http";
    let port = url.port_or_known_default().ok_or(InvalidEndpoint)?;
    let host = url.host_str().ok_or(InvalidEndpoint)?.to_owned();
    let agent = ureq::AgentBuilder::new()
        .try_proxy_from_env(false)
        .redirects(0)
        .max_idle_connections(0)
        .timeout(timeout)
        .timeout_connect(timeout)
        .resolver(move |name: &str| {
            if plain {
                return Ok(match host.as_str() {
                    "localhost" => vec![
                        SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, port)),
                        SocketAddr::from(([127, 0, 0, 1], port)),
                    ],
                    "[::1]" => vec![SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, port))],
                    "127.0.0.1" => vec![SocketAddr::from(([127, 0, 0, 1], port))],
                    _ => Vec::new(),
                });
            }
            let (tx, rx) = mpsc::channel();
            DNS.try_send((name.into(), tx))
                .map_err(|_| io::ErrorKind::WouldBlock)?;
            rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .map_err(|_| io::ErrorKind::TimedOut)?
        })
        .build();
    let mut req = agent.request(method, url.as_str());
    if let Some(token) = token {
        req = req.set("Authorization", &format!("Bearer {token}"))
    }
    let result = if let Some(body) = body {
        req.set("Content-Type", "application/sdp")
            .set("Accept", "application/sdp")
            .send_bytes(body.as_bytes())
    } else {
        req.call()
    };
    match result {
        Ok(r) | Err(ureq::Error::Status(_, r)) => Ok(r),
        Err(e) => {
            use std::error::Error;
            if Instant::now() >= deadline
                || e.source()
                    .and_then(|s| s.downcast_ref::<io::Error>())
                    .is_some_and(|e| {
                        matches!(
                            e.kind(),
                            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                        )
                    })
            {
                Err(Timeout)
            } else {
                Err(Network)
            }
        }
    }
}
#[derive(Default)]
pub struct WhipSignalClient;
pub struct WhipSession {
    resource: Option<Url>,
    token: Option<String>,
    answer: String,
    servers: Vec<WhipIceServer>,
    pub(super) candidates: Vec<String>,
}
impl std::fmt::Debug for WhipSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WhipSession(***)")
    }
}
impl WhipSession {
    pub fn answer_sdp(&self) -> &str {
        &self.answer
    }
    pub fn ice_servers(&self) -> &[WhipIceServer] {
        &self.servers
    }
}
fn answer(response: ureq::Response, deadline: Instant) -> Result<String, WhipError> {
    if !matches!(response.all("Content-Type").as_slice(),[v] if is_sdp_content_type(v)) {
        return Err(InvalidAnswerType);
    }
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| {
            if Instant::now() >= deadline || e.kind() == io::ErrorKind::TimedOut {
                Timeout
            } else {
                Network
            }
        })?;
    if Instant::now() >= deadline {
        return Err(Timeout);
    }
    if bytes.len() > LIMIT || bytes.iter().all(u8::is_ascii_whitespace) {
        return Err(InvalidAnswer);
    }
    String::from_utf8(bytes).map_err(|_| InvalidAnswer)
}
impl WhipSignalClient {
    pub fn new() -> Self {
        Self
    }
    pub fn discover_ice_servers(&self, endpoint: &StreamUrl) -> Vec<WhipIceServer> {
        wire(endpoint)
            .and_then(|u| {
                request(
                    "OPTIONS",
                    &u,
                    endpoint.whip_bearer(),
                    None,
                    Instant::now() + Duration::from_secs(2),
                )
            })
            .ok()
            .filter(|r| matches!(r.status(), 200 | 204))
            .map(|r| parse_whip_ice_links(&r.all("Link")))
            .unwrap_or_default()
    }
    pub fn create_session(
        &self,
        endpoint: &StreamUrl,
        offer_sdp: &str,
    ) -> Result<WhipSession, WhipError> {
        self.create(endpoint, offer_sdp, || {})
    }

    pub(super) fn create(
        &self,
        endpoint: &StreamUrl,
        offer_sdp: &str,
        before_cleanup: impl FnOnce(),
    ) -> Result<WhipSession, WhipError> {
        if offer_sdp.len() > LIMIT || offer_sdp.bytes().all(|b| b.is_ascii_whitespace()) {
            return Err(InvalidOffer);
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut url = wire(endpoint)?;
        let mut visited = vec![url.clone()];
        let mut authorized = true;
        loop {
            let token = endpoint.whip_bearer().filter(|_| authorized);
            let r = request("POST", &url, token, Some(offer_sdp), deadline)?;
            let retry_after_seconds = match r.all("Retry-After").as_slice() {
                [v] if matches!(r.status(), 429 | 503) => parse_whip_retry_after(v),
                _ => None,
            };
            let locations = r.all("Location");
            match r.status() {
                307 | 308 => {
                    let [value] = locations.as_slice() else {
                        return Err(RedirectRejected);
                    };
                    let (next, same) = resolve_whip_reference(
                        endpoint,
                        &url,
                        value,
                        WhipReferenceKind::PostRedirect,
                    )?;
                    if visited.len() > 3 || visited.contains(&next) {
                        return Err(RedirectRejected);
                    }
                    authorized &= same;
                    visited.push(next.clone());
                    url = next;
                }
                201 => {
                    let value = match locations.as_slice() {
                        [] => return Err(MissingLocation),
                        [v] if v.trim().is_empty() => return Err(MissingLocation),
                        [v] => *v,
                        _ => return Err(UnsafeLocation),
                    };
                    let (resource, same) = resolve_whip_reference(
                        endpoint,
                        &url,
                        value,
                        WhipReferenceKind::SessionResource,
                    )?;
                    let mut session = WhipSession {
                        candidates: vec![
                            format!("Location: {value}"),
                            format!("Location: {resource}"),
                        ],
                        resource: Some(resource),
                        token: token.filter(|_| same).map(String::from),
                        servers: parse_whip_ice_links(&r.all("Link")),
                        answer: String::new(),
                    };
                    match answer(r, deadline) {
                        Ok(sdp) => {
                            session.answer = sdp;
                            return Ok(session);
                        }
                        Err(e) => {
                            before_cleanup();
                            let _ = self.delete_session(&mut session);
                            return Err(e);
                        }
                    }
                }
                300..=399 => return Err(RedirectRejected),
                401 => return Err(Unauthorized),
                403 => return Err(Forbidden),
                405 => return Err(MethodNotAllowed),
                406 => return Err(NotAcceptable),
                415 => return Err(UnsupportedMediaType),
                429 => {
                    return Err(RateLimited {
                        retry_after_seconds,
                    })
                }
                status @ 500..=599 => {
                    return Err(Server {
                        status,
                        retry_after_seconds,
                    })
                }
                n => return Err(UnexpectedStatus(n)),
            }
        }
    }
    pub fn delete_session(&self, session: &mut WhipSession) -> Result<(), WhipError> {
        let Some(url) = session.resource.take() else {
            return Ok(());
        };
        match request(
            "DELETE",
            &url,
            session.token.as_deref(),
            None,
            Instant::now() + Duration::from_secs(2),
        )?
        .status()
        {
            200 | 204 | 404 | 410 => Ok(()),
            s => Err(DeleteStatus(s)),
        }
    }
}
