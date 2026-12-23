use super::*;
use serde_json::Value;
use std::{io::Read, time::Instant};

const SCOPE: &str = "OAUTH_SCOPE: required scope missing";
const NETWORK: &str = "OAUTH_NETWORK: request failed";
const UNAUTHORIZED: &str = "OAUTH_HTTP: HTTP 401";
const API_UNAUTHORIZED: &str = "OAUTH_API_HTTP: HTTP 401";

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .redirects(0)
        .timeout_connect(Duration::from_secs(3))
        .timeout(timeout)
        .build()
}
fn json(result: Result<ureq::Response, ureq::Error>, api: bool) -> StudioResult<Value> {
    let (limit, invalid, network, prefix) = if api {
        (
            1048576,
            API_RESPONSE,
            "OAUTH_API_NETWORK: request failed",
            "OAUTH_API_HTTP",
        )
    } else {
        (65536, RESPONSE, NETWORK, "OAUTH_HTTP")
    };
    let response = match result {
        Ok(r) | Err(ureq::Error::Status(_, r)) => r,
        Err(_) => return Err(network.into()),
    };
    if response.status() != 200 {
        return Err(format!("{prefix}: HTTP {}", response.status()));
    }
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| network)?;
    if bytes.len() as u64 > limit {
        return Err(invalid.into());
    }
    serde_json::from_slice(&bytes).map_err(|_| invalid.into())
}
pub(super) struct Token {
    access: String,
    refresh: Option<String>,
    expires: u64,
    scopes: Option<Vec<String>>,
}
impl Token {
    fn parse(v: &Value, now: u64) -> StudioResult<Self> {
        let access = v["access_token"]
            .as_str()
            .filter(|s| graphic(s, 4096))
            .ok_or(RESPONSE)?;
        if !v["token_type"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case("bearer"))
        {
            return Err(RESPONSE.into());
        }
        let refresh = match v.get("refresh_token") {
            None | Some(Value::Null) => None,
            Some(t) => Some(
                t.as_str()
                    .filter(|s| graphic(s, 4096))
                    .ok_or(RESPONSE)?
                    .into(),
            ),
        };
        let scopes = match v.get("scope") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.split_ascii_whitespace().map(String::from).collect()),
            Some(Value::Array(a)) => Some(
                a.iter()
                    .map(|s| s.as_str().map(String::from).ok_or(RESPONSE))
                    .collect::<Result<_, _>>()?,
            ),
            _ => return Err(RESPONSE.into()),
        };
        let seconds = match v.get("expires_in") {
            None | Some(Value::Null) => 3600,
            Some(n) => match n.as_u64().ok_or(RESPONSE)? {
                0 => 3600,
                n => n.min(31_536_000),
            },
        };
        Ok(Self {
            access: access.into(),
            refresh,
            expires: now.saturating_add(seconds * 1000),
            scopes,
        })
    }
}
pub(super) fn title(value: &Value) -> String {
    flat_core::redact_sensitive_text(
        &value
            .as_str()
            .unwrap_or_default()
            .chars()
            .filter(|c| !c.is_control())
            .take(100)
            .collect::<String>(),
    )
    .chars()
    .take(100)
    .collect()
}
impl Core {
    fn token(
        &self,
        p: OAuthProvider,
        client: &Client,
        fields: &[(&str, &str)],
    ) -> StudioResult<Token> {
        let mut form = fields.to_vec();
        if let Some(secret) = &client.client_secret {
            form.push(("client_secret", secret))
        }
        let result = agent(self.hooks.http_timeout)
            .post(&self.endpoints(p).token)
            .send_form(&form);
        Token::parse(&json(result, false)?, (self.hooks.now_ms)())
    }
    pub(super) fn revoke(
        &self,
        p: OAuthProvider,
        client: &Client,
        access: &str,
        refresh: Option<&str>,
    ) {
        let e = self.endpoints(p);
        // A cancelled exchange may already have spent one HTTP timeout in flight.
        let timeout = self
            .hooks
            .http_timeout
            .min(self.hooks.io_timeout)
            .min(Duration::from_secs(5));
        let request = agent(timeout).post(&e.revoke);
        let _ = match p {
            Youtube => request.send_form(&[("token", refresh.unwrap_or(access))]),
            Twitch => request.send_form(&[("client_id", &client.client_id), ("token", access)]),
        };
    }
    fn identity(&self, p: OAuthProvider, client: &Client, s: &mut Session) -> StudioResult<()> {
        let e = self.endpoints(p);
        let agent = agent(self.hooks.http_timeout);
        match p {
            Youtube => {
                let v = json(
                    agent
                        .get(&format!(
                            "{}/youtube/v3/channels?part=snippet&mine=true",
                            e.api_origin
                        ))
                        .set("Authorization", &format!("Bearer {}", s.access_token))
                        .call(),
                    true,
                )?;
                let item = v["items"]
                    .as_array()
                    .ok_or(RESPONSE)?
                    .first()
                    .ok_or("OAUTH_NO_CHANNEL: no channel")?;
                s.account_id = item["id"].as_str().ok_or(RESPONSE)?.into();
                s.account_name = title(&item["snippet"]["title"]);
            }
            Twitch => {
                let v = json(
                    agent
                        .get(&e.validate)
                        .set("Authorization", &format!("OAuth {}", s.access_token))
                        .call(),
                    false,
                )?;
                if v["client_id"].as_str() != Some(&client.client_id) {
                    return Err(RESPONSE.into());
                }
                let id = v["user_id"].as_str().ok_or(RESPONSE)?;
                if !s.account_id.is_empty() && s.account_id != id {
                    return Err(RESPONSE.into());
                }
                s.account_id = id.into();
                s.account_name = v["login"].as_str().ok_or(RESPONSE)?.into();
                if v.get("scopes").is_some_and(|scopes| {
                    !scopes
                        .as_array()
                        .is_some_and(|a| a.iter().any(|x| x == &e.scope))
                }) {
                    return Err(SCOPE.into());
                }
            }
        }
        if !s.valid_identity(p) {
            return Err(RESPONSE.into());
        }
        s.validated_at_ms = (self.hooks.now_ms)();
        Ok(())
    }
    pub(super) fn exchange(
        &self,
        p: OAuthProvider,
        client: &Client,
        code: &str,
        redirect: &str,
        verifier: &str,
    ) -> StudioResult<()> {
        if lock(&self.state).pending != Some(p) {
            return Err(CANCELLED.into());
        }
        let token = self.token(
            p,
            client,
            &[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", redirect),
                ("client_id", &client.client_id),
                ("code_verifier", verifier),
            ],
        )?;
        let mut session = Session {
            access_token: token.access,
            refresh_token: token.refresh,
            expires_at_ms: token.expires,
            scopes: token.scopes.unwrap_or_default(),
            account_id: String::new(),
            account_name: String::new(),
            validated_at_ms: 0,
        };
        let result = if lock(&self.state).pending != Some(p) {
            Err(CANCELLED.into())
        } else if !session.scopes.contains(&self.endpoints(p).scope) {
            Err(SCOPE.into())
        } else {
            self.identity(p, client, &mut session)
                .and_then(|_| self.finish(p, Ok(session.clone())))
        };
        if result.is_err() {
            self.revoke(
                p,
                client,
                &session.access_token,
                session.refresh_token.as_deref(),
            )
        }
        result
    }

    fn refresh_token(
        &self,
        p: OAuthProvider,
        generation: u64,
        c: &Client,
        s: &mut Session,
        forced: bool,
    ) -> StudioResult<bool> {
        let now = (self.hooks.now_ms)();
        let Some(refresh) = &s.refresh_token else {
            return if !forced && now < s.expires_at_ms {
                Ok(false)
            } else {
                Err(REAUTH.into())
            };
        };
        let token = match self.token(
            p,
            c,
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh),
                ("client_id", &c.client_id),
            ],
        ) {
            Ok(t) => t,
            Err(e) if matches!(e.as_str(), "OAUTH_HTTP: HTTP 400" | UNAUTHORIZED) => {
                return Err(REAUTH.into())
            }
            Err(e)
                if !forced
                    && (self.hooks.now_ms)() < s.expires_at_ms
                    && (e == NETWORK
                        || e == "OAUTH_HTTP: HTTP 429"
                        || e.starts_with("OAUTH_HTTP: HTTP 5")) =>
            {
                return Ok(false)
            }
            Err(e) => return Err(e),
        };
        if let Some(scopes) = token.scopes {
            if !scopes.contains(&self.endpoints(p).scope) {
                self.revoke(p, c, &token.access, token.refresh.as_deref());
                return Err(REAUTH.into());
            }
            s.scopes = scopes;
        }
        s.access_token = token.access;
        s.expires_at_ms = token.expires;
        if token.refresh.is_some() {
            s.refresh_token = token.refresh
        }
        // Rotation can invalidate the old refresh token even if validation fails.
        self.save_session(p, generation, s)?;
        Ok(true)
    }

    fn renew(
        &self,
        p: OAuthProvider,
        generation: u64,
        c: &Client,
        s: &mut Session,
        forced: bool,
    ) -> StudioResult<()> {
        let now = (self.hooks.now_ms)();
        let refresh = forced || now.saturating_add(60000) >= s.expires_at_ms;
        let validate = p == Twitch && now.saturating_sub(s.validated_at_ms) >= 3600000;
        let refreshed = refresh && self.refresh_token(p, generation, c, s, forced)?;
        if !validate {
            return Ok(());
        }
        let mut result = self.identity(p, c, s);
        if !refreshed && matches!(&result, Err(e) if e == UNAUTHORIZED) {
            self.refresh_token(p, generation, c, s, true)?;
            result = self.identity(p, c, s);
        }
        match result {
            Err(e) if matches!(e.as_str(), UNAUTHORIZED | SCOPE | RESPONSE) => {
                return Err(REAUTH.into());
            }
            other => other?,
        }
        self.save_session(p, generation, s)
    }

    fn save_session(&self, p: OAuthProvider, generation: u64, s: &Session) -> StudioResult<()> {
        let dir = lock(&self.store);
        let mut next = lock(&self.state).clone();
        if next.generation[p as usize] != generation {
            return Err(NOT_CONNECTED.into());
        }
        next.credentials
            .accounts
            .get_mut(&p)
            .ok_or(NOT_CONNECTED)?
            .session = Some(s.clone());
        next.credentials.save(dir.as_ref())?;
        self.publish(next);
        Ok(())
    }

    // The per-provider gate also shares failures with callers already waiting on the same flight.
    fn bearer(
        &self,
        p: OAuthProvider,
        generation: u64,
        rejected: Option<&str>,
    ) -> StudioResult<(Client, Session)> {
        let started = Instant::now();
        let mut flight = lock(&self.refresh[p as usize]);
        let (c, mut s) = {
            let state = lock(&self.state);
            if state.generation[p as usize] != generation {
                return Err(if state.reauth[p as usize] {
                    REAUTH
                } else {
                    NOT_CONNECTED
                }
                .into());
            }
            let a = state.credentials.accounts.get(&p).ok_or(NOT_CONNECTED)?;
            (a.client.clone(), a.session.clone().ok_or(NOT_CONNECTED)?)
        };
        if rejected.is_some_and(|t| t != s.access_token) {
            return Ok((c, s));
        }
        if flight.generation == generation
            && flight.finished.is_some_and(|end| end >= started)
            && (rejected.is_none() || flight.forced)
        {
            if let Some(e) = &flight.error {
                return Err(e.clone());
            }
            return Ok((c, s));
        }
        let result = self.renew(p, generation, &c, &mut s, rejected.is_some());
        *flight = Refresh {
            generation,
            finished: Some(Instant::now()),
            forced: rejected.is_some(),
            error: result.as_ref().err().cloned(),
        };
        if result.as_ref().err().map(String::as_str) == Some(REAUTH) {
            self.clear(p, Some(generation))?;
        }
        result?;
        Ok((c, s))
    }
}
#[derive(Default)]
pub(super) struct Refresh {
    generation: u64,
    finished: Option<Instant>,
    forced: bool,
    error: Option<String>,
}

impl OAuthManager {
    pub(crate) fn account(&self, p: OAuthProvider) -> StudioResult<(u64, String)> {
        let state = lock(&self.core.state);
        let s = state
            .credentials
            .accounts
            .get(&p)
            .and_then(|a| a.session.as_ref())
            .ok_or(NOT_CONNECTED)?;
        Ok((
            state.generation[p as usize],
            if p == Youtube {
                s.account_id.clone()
            } else {
                s.account_name.clone()
            },
        ))
    }
    pub(crate) fn chat_endpoint(&self) -> Option<String> {
        self.core.hooks.chat_endpoint_override.clone()
    }
    pub(crate) fn youtube_chat(
        &self,
        generation: u64,
        path: &str,
        query: &[(&str, &str)],
    ) -> StudioResult<Value> {
        let origin = match &self.core.hooks.chat_endpoint_override {
            Some(endpoint) => {
                crate::chat::loopback_endpoint(crate::chat::ChatPlatform::YouTube, endpoint)
                    .ok_or(INVALID)?
            }
            None => self.core.endpoints(Youtube).api_origin,
        };
        self.authorized_get(Youtube, generation, &format!("{origin}{path}"), query)
    }

    pub(super) fn stream_api(
        &self,
        p: OAuthProvider,
        generation: u64,
        path: &str,
    ) -> StudioResult<Value> {
        let origin = self.core.endpoints(p).api_origin;
        self.authorized_get(p, generation, &format!("{origin}{path}"), &[])
    }

    fn authorized_get(
        &self,
        p: OAuthProvider,
        generation: u64,
        url: &str,
        query: &[(&str, &str)],
    ) -> StudioResult<Value> {
        let core = &self.core;
        let mut rejected = None;
        loop {
            let (client, s) = core.bearer(p, generation, rejected.as_deref())?;
            let mut request = agent(core.hooks.http_timeout)
                .get(url)
                .set("Authorization", &format!("Bearer {}", s.access_token));
            if p == Twitch {
                request = request
                    .set("Client-Id", &client.client_id)
                    .query("broadcaster_id", &s.account_id)
            }
            for (key, value) in query {
                request = request.query(key, value)
            }
            let result = json(request.call(), true);
            if lock(&core.state).generation[p as usize] != generation {
                return Err(NOT_CONNECTED.into());
            }
            if !matches!(&result, Err(e) if e == API_UNAUTHORIZED) {
                return result;
            }
            if rejected.is_some() {
                core.clear(p, Some(generation))?;
                return Err(REAUTH.into());
            }
            rejected = Some(s.access_token);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
    };

    const NOW: u64 = 7_200_000;

    fn twitch(
        dir: &std::path::Path,
        expires_at_ms: u64,
        validated_at_ms: u64,
        replies: Vec<(u16, &'static str)>,
    ) -> (OAuthManager, JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let mut hooks = OAuthHooks::loopback(dir.to_owned(), &origin);
        hooks.now_ms = Arc::new(|| NOW);
        hooks.http_timeout = Duration::from_secs(2);
        let manager = OAuthManager::with_hooks(hooks).unwrap();
        manager
            .set_client(OAuthClientRequest {
                provider: Twitch,
                client_id: "client".into(),
                client_secret: None,
                redirect_port: Some(4455),
            })
            .unwrap();
        lock(&manager.core.state)
            .credentials
            .accounts
            .get_mut(&Twitch)
            .unwrap()
            .session = Some(Session {
            access_token: "A1".into(),
            refresh_token: Some("R1".into()),
            expires_at_ms,
            scopes: vec![production_endpoints(Twitch).scope],
            account_id: "123".into(),
            account_name: "tester".into(),
            validated_at_ms,
        });
        let server = thread::spawn(move || {
            let mut requests = Vec::new();
            for (status, body) in replies {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut reader = BufReader::new(&socket);
                let mut head = String::new();
                while !head.ends_with("\r\n\r\n") {
                    assert_ne!(reader.read_line(&mut head).unwrap(), 0);
                }
                let length = head
                    .lines()
                    .filter_map(|s| s.split_once(':'))
                    .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                    .map_or(0, |(_, v)| v.trim().parse().unwrap());
                let mut form = vec![0; length];
                reader.read_exact(&mut form).unwrap();
                requests.push(head + std::str::from_utf8(&form).unwrap());
                write!(socket, "HTTP/1.1 {status} Mock\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
            }
            requests
        });
        (manager, server)
    }

    #[test]
    fn twitch_validate_503_after_rotation_keeps_new_refresh_token() {
        for forced in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut replies = vec![
                (
                    200,
                    r#"{"access_token":"A2","refresh_token":"R2","expires_in":1,"token_type":"bearer"}"#,
                ),
                (503, "{}"),
                (400, "{}"),
            ];
            let expires = if forced {
                replies.insert(0, (401, "{}"));
                NOW + 120_000
            } else {
                NOW
            };
            let (manager, server) = twitch(dir.path(), expires, 0, replies);
            let bearer = || manager.core.bearer(Twitch, 0, None);
            assert_eq!(bearer().unwrap_err(), "OAUTH_HTTP: HTTP 503");
            let saved = Credentials::load(dir.path()).unwrap();
            let session = saved.accounts[&Twitch].session.as_ref().unwrap();
            assert_eq!(session.refresh_token.as_deref(), Some("R2"));
            assert_eq!(session.access_token, "A2");
            assert_eq!(session.expires_at_ms, NOW + 1000);
            assert_eq!(session.validated_at_ms, 0);
            assert_eq!(bearer().unwrap_err(), REAUTH);
            let requests = server.join().unwrap();
            let start = usize::from(forced);
            assert!(requests[start].contains("refresh_token=R1"));
            assert!(requests[start + 1].starts_with("GET /oauth2/validate "));
            assert!(requests[start + 2].contains("refresh_token=R2"));
        }
    }

    #[test]
    fn token_response_accepts_null_optional_fields() {
        let dir = tempfile::tempdir().unwrap();
        let (manager, server) = twitch(
            dir.path(),
            NOW,
            NOW,
            vec![(
                200,
                r#"{"access_token":"A2","token_type":"bearer","expires_in":null,"refresh_token":null,"scope":null}"#,
            )],
        );
        let (_, s) = manager.core.bearer(Twitch, 0, None).unwrap();
        assert_eq!(s.access_token, "A2");
        assert_eq!(s.expires_at_ms, NOW + 3_600_000);
        assert_eq!(s.refresh_token.as_deref(), Some("R1"));
        assert_eq!(s.scopes, [production_endpoints(Twitch).scope]);
        server.join().unwrap();
    }
}
