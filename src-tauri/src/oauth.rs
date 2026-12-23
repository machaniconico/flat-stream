//! Native authorization. Only public account metadata crosses the status boundary.
use crate::{
    engine::{epoch_ms, lock, StudioResult},
    obs_ws::sha256,
    signaling, updater,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use flat_core::StreamPlatform;
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    thread::JoinHandle,
    time::Duration,
};

mod callback;
mod http;
mod store;
mod streams;
use store::{Client, Credentials, Session};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum OAuthProvider {
    Youtube,
    Twitch,
}
use OAuthProvider::{Twitch, Youtube};

#[derive(Clone, Copy, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum OAuthPhase {
    Disconnected,
    Pending,
    Connected,
    NeedsReauth,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct OAuthAccountStatus {
    pub provider: OAuthProvider,
    pub phase: OAuthPhase,
    pub client_id: Option<String>,
    pub client_secret_set: bool,
    pub redirect_port: Option<u16>,
    pub account_id: Option<String>,
    pub account_name: Option<String>,
    pub scopes: Vec<String>,
    pub last_error: Option<String>,
}
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct OAuthStatus {
    pub accounts: Vec<OAuthAccountStatus>,
    pub revision: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OAuthClientRequest {
    pub provider: OAuthProvider,
    pub client_id: String,
    #[serde(default)]
    pub client_secret: Option<String>,
    #[serde(default)]
    pub redirect_port: Option<u16>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthStreamKey {
    pub provider: OAuthProvider,
    pub platform: StreamPlatform,
    pub url_base: String,
    pub stream_key: String,
    pub stream_id: Option<String>,
    pub title: Option<String>,
    pub alternatives: Vec<OAuthStreamChoice>,
}
#[derive(Serialize)]
pub struct OAuthStreamChoice {
    pub id: String,
    pub title: String,
}

macro_rules! redact {
    ($($ty:ty),*) => {
        $(
            impl std::fmt::Debug for $ty {
                fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str(concat!(stringify!($ty), " [redacted]"))
                }
            }
        )*
    };
}

redact!(
    OAuthClientRequest,
    OAuthStreamKey,
    OAuthManager,
    OAuthHooks,
    Client,
    Session,
    Credentials,
    State,
    Core,
    store::Account,
    callback::Flow,
    http::Token
);

#[doc(hidden)]
pub struct OAuthEndpoints {
    pub authorize: String,
    pub token: String,
    pub revoke: String,
    pub validate: String,
    pub api_origin: String,
    pub scope: String,
    pub redirect_host: String,
}
#[doc(hidden)]
pub fn production_endpoints(provider: OAuthProvider) -> OAuthEndpoints {
    match provider {
        Youtube => OAuthEndpoints {
            authorize: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            token: "https://oauth2.googleapis.com/token".into(),
            revoke: "https://oauth2.googleapis.com/revoke".into(),
            validate: String::new(),
            api_origin: "https://www.googleapis.com".into(),
            scope: "https://www.googleapis.com/auth/youtube.readonly".into(),
            redirect_host: "127.0.0.1".into(),
        },
        Twitch => OAuthEndpoints {
            authorize: "https://id.twitch.tv/oauth2/authorize".into(),
            token: "https://id.twitch.tv/oauth2/token".into(),
            revoke: "https://id.twitch.tv/oauth2/revoke".into(),
            validate: "https://id.twitch.tv/oauth2/validate".into(),
            api_origin: "https://api.twitch.tv".into(),
            scope: "channel:read:stream_key".into(),
            redirect_host: "localhost".into(),
        },
    }
}
#[doc(hidden)]
pub fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(sha256(verifier.as_bytes()))
}

type Opener = Arc<dyn Fn(&str) -> StudioResult<()> + Send + Sync>;
#[doc(hidden)]
pub struct OAuthHooks {
    pub store_dir: PathBuf,
    pub endpoint_origin: String,
    pub chat_endpoint_override: Option<String>,
    pub open_browser: Opener,
    pub now_ms: Arc<dyn Fn() -> u64 + Send + Sync>,
    pub generate: fn() -> StudioResult<String>,
    pub callback_timeout: Duration,
    pub io_timeout: Duration,
    pub http_timeout: Duration,
}
impl OAuthHooks {
    pub fn loopback(store_dir: PathBuf, endpoint_origin: &str) -> Self {
        Self {
            store_dir,
            endpoint_origin: endpoint_origin.into(),
            chat_endpoint_override: None,
            open_browser: Arc::new(|_| Ok(())),
            now_ms: Arc::new(epoch_ms),
            generate: signaling::token,
            callback_timeout: Duration::from_secs(300),
            io_timeout: Duration::from_secs(5),
            http_timeout: Duration::from_secs(10),
        }
    }
}

const STORE: &str = "OAUTH_STORE: credentials unavailable";
const INVALID: &str = "OAUTH_CLIENT_INVALID: invalid client configuration";
const CANCELLED: &str = "OAUTH_CANCELLED: login cancelled";
const NOT_CONNECTED: &str = "OAUTH_NOT_CONNECTED: account not connected";
const REAUTH: &str = "OAUTH_REAUTH: login required";
const RESPONSE: &str = "OAUTH_RESPONSE: invalid provider response";
pub(crate) const API_RESPONSE: &str = "OAUTH_API_RESPONSE: invalid API response";
fn graphic(s: &str, max: usize) -> bool {
    (1..=max).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_graphic())
}

#[derive(Default, Clone)]
struct State {
    credentials: Credentials,
    revision: u64,
    pending: Option<OAuthProvider>,
    reauth: [bool; 2],
    errors: [Option<String>; 2],
    generation: [u64; 2],
}
impl State {
    fn status(&self) -> OAuthStatus {
        let accounts = [Youtube, Twitch]
            .into_iter()
            .map(|provider| {
                let i = provider as usize;
                let a = self.credentials.accounts.get(&provider);
                let session = a.and_then(|a| a.session.as_ref());
                let phase = if self.pending == Some(provider) {
                    OAuthPhase::Pending
                } else if session.is_some() {
                    OAuthPhase::Connected
                } else if self.reauth[i] {
                    OAuthPhase::NeedsReauth
                } else {
                    OAuthPhase::Disconnected
                };
                OAuthAccountStatus {
                    provider,
                    phase,
                    client_id: a.map(|a| a.client.client_id.clone()),
                    client_secret_set: a.is_some_and(|a| a.client.client_secret.is_some()),
                    redirect_port: a.and_then(|a| a.client.redirect_port),
                    account_id: session.map(|s| s.account_id.clone()),
                    account_name: session.map(|s| s.account_name.clone()),
                    scopes: session.map(|s| s.scopes.clone()).unwrap_or_default(),
                    last_error: self.errors[i].clone(),
                }
            })
            .collect();
        OAuthStatus {
            accounts,
            revision: self.revision,
        }
    }
}

// Writers take store before state. Readers never queue behind disk or network I/O.
struct Core {
    hooks: OAuthHooks,
    state: Mutex<State>,
    store: Mutex<Option<PathBuf>>,
    refresh: [Mutex<http::Refresh>; 2],
}
impl Core {
    fn endpoints(&self, p: OAuthProvider) -> OAuthEndpoints {
        let mut e = production_endpoints(p);
        let origin = &self.hooks.endpoint_origin;
        if !origin.is_empty() {
            for url in [
                &mut e.authorize,
                &mut e.token,
                &mut e.revoke,
                &mut e.validate,
            ] {
                if let Some((_, path)) = url.trim_start_matches("https://").split_once('/') {
                    *url = format!("{origin}/{path}");
                }
            }
            e.api_origin = origin.clone();
        }
        e
    }
    fn publish(&self, mut next: State) {
        next.revision += 1;
        *lock(&self.state) = next;
    }
    fn finish(&self, p: OAuthProvider, result: StudioResult<Session>) -> StudioResult<()> {
        let dir = lock(&self.store);
        let mut next = lock(&self.state).clone();
        if next.pending != Some(p) {
            return Err(CANCELLED.into());
        }
        next.pending = None;
        let outcome = result.and_then(|session| {
            let mut credentials = next.credentials.clone();
            credentials.accounts.get_mut(&p).ok_or(STORE)?.session = Some(session);
            credentials.save(dir.as_ref())?;
            next.credentials = credentials;
            next.reauth[p as usize] = false;
            next.generation[p as usize] += 1;
            Ok(())
        });
        next.errors[p as usize] = outcome.as_ref().err().cloned();
        self.publish(next);
        outcome
    }

    fn clear(
        &self,
        p: OAuthProvider,
        generation: Option<u64>,
    ) -> StudioResult<Option<(Client, Session)>> {
        let dir = lock(&self.store);
        let mut next = lock(&self.state).clone();
        let i = p as usize;
        if generation.is_some_and(|g| g != next.generation[i]) {
            return Err(NOT_CONNECTED.into());
        }
        if generation.is_none()
            && !next.credentials.accounts.contains_key(&p)
            && !next.reauth[i]
            && next.errors[i].is_none()
        {
            return dir.as_ref().map(|_| None).ok_or_else(|| STORE.into());
        }
        let old = next
            .credentials
            .accounts
            .get_mut(&p)
            .and_then(|a| a.session.take().map(|s| (a.client.clone(), s)));
        next.generation[i] += 1;
        next.reauth[i] = generation.is_some();
        next.errors[i] = generation.map(|_| REAUTH.into());
        let credentials = next.credentials.clone();
        self.publish(next);
        credentials.save(dir.as_ref())?;
        Ok(old)
    }
}

pub struct OAuthManager {
    core: Arc<Core>,
    lifecycle: Mutex<Option<JoinHandle<()>>>,
}
impl Default for OAuthManager {
    fn default() -> Self {
        Self::new()
    }
}
impl OAuthManager {
    fn build(hooks: OAuthHooks) -> Self {
        Self {
            core: Arc::new(Core {
                hooks,
                state: Mutex::default(),
                store: Mutex::default(),
                refresh: Default::default(),
            }),
            lifecycle: Mutex::default(),
        }
    }
    pub fn new() -> Self {
        let mut hooks = OAuthHooks::loopback(PathBuf::new(), "");
        hooks.open_browser = Arc::new(callback::open);
        Self::build(hooks)
    }
    #[doc(hidden)]
    pub fn with_hooks(hooks: OAuthHooks) -> StudioResult<Self> {
        let origin = &hooks.endpoint_origin;
        let authority = origin.strip_prefix("http://").ok_or(INVALID)?;
        if !updater::valid_url(origin, true)
            || authority.starts_with('[')
            || crate::chat::loopback_authority(authority).is_none()
        {
            return Err(INVALID.into());
        }
        let dir = hooks.store_dir.clone();
        let manager = Self::build(hooks);
        manager.set_store_dir(dir)?;
        Ok(manager)
    }
    pub fn set_store_dir(&self, dir: PathBuf) -> StudioResult<()> {
        let _guard = lock(&self.lifecycle);
        let mut store = lock(&self.core.store);
        if store.is_some() || dir.as_os_str().is_empty() {
            return Err(STORE.into());
        }
        let credentials = Credentials::load(&dir).unwrap_or_default();
        *store = Some(dir);
        self.core.publish(State {
            credentials,
            ..Default::default()
        });
        Ok(())
    }
    pub fn status(&self) -> OAuthStatus {
        lock(&self.core.state).status()
    }
    pub fn set_client(&self, request: OAuthClientRequest) -> StudioResult<OAuthStatus> {
        let _guard = lock(&self.lifecycle);
        let dir = lock(&self.core.store);
        if dir.is_none() {
            return Err(STORE.into());
        }
        let mut next = lock(&self.core.state).clone();
        let p = request.provider;
        let old = next.credentials.accounts.get(&p);
        if next.pending == Some(p) || old.is_some_and(|a| a.session.is_some()) {
            return Err("OAUTH_CLIENT_LOCKED: account in use".into());
        }
        let client_secret = request
            .client_secret
            .or_else(|| {
                old.filter(|a| a.client.client_id == request.client_id)
                    .and_then(|a| a.client.client_secret.clone())
            })
            .filter(|s| !s.is_empty());
        let client = Client {
            client_id: request.client_id,
            client_secret,
            redirect_port: request.redirect_port,
        };
        if !client.valid() {
            return Err(INVALID.into());
        }
        next.credentials.accounts.insert(
            p,
            store::Account {
                client,
                session: None,
            },
        );
        next.credentials.save(dir.as_ref())?;
        next.errors[p as usize] = None;
        next.reauth[p as usize] = false;
        self.core.publish(next);
        Ok(self.status())
    }
    fn cancel(&self, worker: &mut Option<JoinHandle<()>>) {
        {
            let _writer = lock(&self.core.store);
            let mut state = lock(&self.core.state);
            if let Some(p) = state.pending.take() {
                state.errors[p as usize] = Some(CANCELLED.into());
                state.revision += 1;
            }
        }
        if let Some(handle) = worker.take() {
            handle.thread().unpark();
            let _ = handle.join();
        }
    }
    pub fn cancel_login(&self) -> OAuthStatus {
        self.cancel(&mut lock(&self.lifecycle));
        self.status()
    }
    pub fn shutdown(&self) {
        self.cancel(&mut lock(&self.lifecycle))
    }
    pub fn logout(&self, p: OAuthProvider) -> StudioResult<OAuthStatus> {
        let mut worker = lock(&self.lifecycle);
        if lock(&self.core.state).pending == Some(p) {
            self.cancel(&mut worker)
        }
        if let Some((client, s)) = self.core.clear(p, None)? {
            self.core
                .revoke(p, &client, &s.access_token, s.refresh_token.as_deref());
        }
        Ok(self.status())
    }
}
impl Drop for OAuthManager {
    fn drop(&mut self) {
        self.shutdown()
    }
}
