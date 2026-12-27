//! User-initiated metadata checks only. "Verified" indicates the presence of
//! well-formed integrity metadata, never authentication of a binary.
use crate::{
    chat::loopback_authority,
    engine::{lock, StudioEngine, StudioResult},
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    cmp::Ordering,
    env, fmt,
    io::Read,
    net::Ipv4Addr,
    process::{Command, Stdio},
    str::FromStr,
    time::Duration,
};

pub const DEFAULT_UPDATE_ENDPOINT: &str =
    "https://api.github.com/repos/machaniconico/flat-stream/releases/latest";
pub const RELEASES_PAGE_URL: &str = "https://github.com/machaniconico/flat-stream/releases";
pub const UPDATE_ENDPOINT_ENV: &str = "FLAT_STREAM_UPDATE_ENDPOINT";
pub const USER_AGENT: &str = "flat-stream-updater";
pub const MAX_RESPONSE_BYTES: usize = 1_048_576;
pub const MAX_NOTES_CHARS: usize = 8000;
pub const MAX_URL_BYTES: usize = 2048;
pub const ERR_ENDPOINT_INVALID: &str =
    "UPDATE_ENDPOINT_INVALID: Update endpoint URL is not allowed";
pub const ERR_NETWORK: &str = "UPDATE_NETWORK: Update server could not be reached";
pub const ERR_RESPONSE_INVALID: &str =
    "UPDATE_RESPONSE_INVALID: Update server response is not a valid update manifest";
pub const ERR_VERSION_INVALID: &str = "UPDATE_VERSION_INVALID: Current version is not valid SemVer";
pub const ERR_ON_AIR: &str = "UPDATE_ON_AIR: Stop recording, streaming, replay and virtual camera before installing an update";
pub const ERR_NOT_CHECKED: &str = "UPDATE_NOT_CHECKED: Check for updates before installing";
pub const ERR_VERSION_MISMATCH: &str =
    "UPDATE_VERSION_MISMATCH: Requested version does not match the latest checked version";
pub const ERR_NOT_AVAILABLE: &str = "UPDATE_NOT_AVAILABLE: No newer version is available";
pub const ERR_UNVERIFIED: &str = "UPDATE_UNVERIFIED: Update has no verifiable signature or checksum; install it from the release page";
pub const ERR_OPEN_FAILED: &str = "UPDATE_OPEN_FAILED: Could not open the release page";

pub fn err_http(code: u16) -> String {
    format!("UPDATE_HTTP: Update server returned HTTP {code}")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UpdateStatus {
    UpToDate,
    UpdateAvailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UpdateSource {
    Manifest,
    GithubRelease,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UpdateIntegrity {
    Verified,
    Unverified,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckResult {
    pub status: UpdateStatus,
    pub current_version: String,
    pub latest_version: String,
    pub source: UpdateSource,
    pub integrity: UpdateIntegrity,
    pub install_allowed: bool,
    pub notes: Option<String>,
    pub published_at: Option<String>,
    pub release_url: String,
    pub target: String,
    pub prerelease: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInstallPlan {
    pub version: String,
    pub target: String,
    pub download_url: String,
    pub sha256: Option<String>,
    pub signature: Option<String>,
    pub integrity: UpdateIntegrity,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum PreId {
    Numeric(u64),
    Alpha(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Vec<PreId>,
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        // Stable releases sort above prereleases of the same core.
        (
            self.major,
            self.minor,
            self.patch,
            self.pre.is_empty(),
            &self.pre,
        )
            .cmp(&(
                other.major,
                other.minor,
                other.patch,
                other.pre.is_empty(),
                &other.pre,
            ))
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        for (i, id) in self.pre.iter().enumerate() {
            f.write_str(if i == 0 { "-" } else { "." })?;
            match id {
                PreId::Numeric(n) => write!(f, "{n}")?,
                PreId::Alpha(s) => f.write_str(s)?,
            }
        }
        Ok(())
    }
}

fn identifier(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn number(s: &str) -> Result<u64, &'static str> {
    if (s.len() > 1 && s.starts_with('0')) || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ERR_VERSION_INVALID);
    }
    s.parse().map_err(|_| ERR_VERSION_INVALID)
}

impl FromStr for SemVer {
    type Err = &'static str;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.len() > 128 || !s.is_ascii() {
            return Err(ERR_VERSION_INVALID);
        }
        let mut core = s.strip_prefix('v').unwrap_or(s);
        if let Some((version, build)) = core.split_once('+') {
            if !build.split('.').all(identifier) {
                return Err(ERR_VERSION_INVALID);
            }
            core = version;
        }
        let mut pre = Vec::new();
        if let Some((version, ids)) = core.split_once('-') {
            core = version;
            for id in ids.split('.') {
                if !identifier(id) {
                    return Err(ERR_VERSION_INVALID);
                }
                pre.push(if id.bytes().all(|b| b.is_ascii_digit()) {
                    PreId::Numeric(number(id)?)
                } else {
                    PreId::Alpha(id.into())
                });
            }
        }
        let (major, rest) = core.split_once('.').ok_or(ERR_VERSION_INVALID)?;
        let (minor, patch) = rest.split_once('.').ok_or(ERR_VERSION_INVALID)?;
        Ok(Self {
            major: number(major)?,
            minor: number(minor)?,
            patch: number(patch)?,
            pre,
        })
    }
}

pub(crate) fn valid_host(host: &str) -> bool {
    if host == "[::1]" {
        return true;
    }
    if host.len() > 253
        || !host.split('.').all(|label| {
            label.len() <= 63
                && identifier(label)
                && !label.starts_with('-')
                && !label.ends_with('-')
        })
    {
        return false;
    }
    let last = host.rsplit('.').next().unwrap_or_default();
    !last.bytes().all(|b| b.is_ascii_digit()) || host.parse::<Ipv4Addr>().is_ok()
}

pub(crate) fn valid_url(url: &str, allow_loopback_http: bool) -> bool {
    if url.len() > MAX_URL_BYTES
        || !url
            .bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'#' | b'\\' | b'@'))
    {
        return false;
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?']).next().unwrap_or_default();
    let (host, port) = if authority == "[::1]" {
        (authority, None)
    } else if let Some((name, port)) = authority.rsplit_once(':') {
        (name, Some(port))
    } else {
        (authority, None)
    };
    if !valid_host(host)
        || port.is_some_and(|p| {
            p.len() > 5
                || p.starts_with('0')
                || !p.bytes().all(|b| b.is_ascii_digit())
                || p.parse::<u16>().is_err()
        })
    {
        return false;
    }
    scheme == "https"
        || (allow_loopback_http
            && scheme == "http"
            && loopback_authority(&format!(
                "{}:{}",
                host.to_ascii_lowercase(),
                port.unwrap_or("80")
            ))
            .is_some())
}

pub fn validate_endpoint_url(url: &str) -> StudioResult<()> {
    valid_url(url, true)
        .then_some(())
        .ok_or_else(|| ERR_ENDPOINT_INVALID.into())
}

pub fn validate_download_url(url: &str) -> StudioResult<()> {
    valid_url(url, false)
        .then_some(())
        .ok_or_else(|| ERR_RESPONSE_INVALID.into())
}

pub fn validate_release_page_url(url: &str) -> StudioResult<()> {
    match url.strip_prefix(RELEASES_PAGE_URL) {
        Some("" | "/latest") => Ok(()),
        Some(path)
            if path.strip_prefix("/tag/").is_some_and(|tag| {
                (1..=64).contains(&tag.len())
                    && tag
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            }) =>
        {
            Ok(())
        }
        _ => Err(ERR_RESPONSE_INVALID.into()),
    }
}

pub fn resolve_endpoint(value: Option<&str>) -> StudioResult<String> {
    let endpoint = value
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_UPDATE_ENDPOINT);
    validate_endpoint_url(endpoint)?;
    Ok(endpoint.into())
}

pub fn open_command(os: &str, url: &str) -> StudioResult<(String, Vec<String>)> {
    validate_release_page_url(url).map_err(|_| ERR_OPEN_FAILED)?;
    browser_command(os, url)
}

pub(crate) fn browser_command(os: &str, url: &str) -> StudioResult<(String, Vec<String>)> {
    match os {
        "macos" => Ok(("open".into(), vec![url.into()])),
        "linux" => Ok(("xdg-open".into(), vec![url.into()])),
        "windows" => Ok((
            "rundll32".into(),
            vec!["url.dll,FileProtocolHandler".into(), url.into()],
        )),
        _ => Err(ERR_OPEN_FAILED.into()),
    }
}

pub fn target_key(os: &str, arch: &str) -> Option<String> {
    let platform = match os {
        "macos" => "darwin",
        "linux" | "windows" => os,
        _ => return None,
    };
    let cpu = match arch {
        "x86_64" | "aarch64" => arch,
        "x86" => "i686",
        "arm" => "armv7",
        _ => return None,
    };
    Some(format!("{platform}-{cpu}"))
}

pub fn current_target() -> String {
    target_key(env::consts::OS, env::consts::ARCH).unwrap_or_else(|| "unknown".into())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateArtifact {
    pub download_url: String,
    pub sha256: Option<String>,
    pub signature: Option<String>,
}

#[derive(Debug)]
pub struct ParsedUpdate {
    pub version: SemVer,
    pub source: UpdateSource,
    pub prerelease: bool,
    pub notes: Option<String>,
    pub published_at: Option<String>,
    pub release_url: String,
    pub artifact: Option<UpdateArtifact>,
}

#[derive(Debug)]
pub struct UpdateCheck {
    pub result: UpdateCheckResult,
    pub artifact: Option<UpdateArtifact>,
}

fn manifest_artifact(platform: &Value) -> Option<UpdateArtifact> {
    let url = platform["url"].as_str()?;
    validate_download_url(url).ok()?;
    let sha256 = platform["sha256"]
        .as_str()
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase);
    let signature = platform["signature"]
        .as_str()
        .filter(|s| {
            (1..=4096).contains(&s.len()) && STANDARD.decode(s).is_ok_and(|bytes| !bytes.is_empty())
        })
        .map(str::to_owned);
    Some(UpdateArtifact {
        download_url: url.into(),
        sha256,
        signature,
    })
}

fn github_asset_digest(asset: &Value) -> Option<String> {
    let digest = asset["digest"].as_str()?;
    let (algorithm, hex) = digest.split_once(':')?;
    if !algorithm.eq_ignore_ascii_case("sha256")
        || hex.len() != 64
        || !hex.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    Some(hex.to_ascii_lowercase())
}

fn github_artifact(asset: &Value, target: &str) -> Option<UpdateArtifact> {
    let name = asset["name"].as_str()?;
    if !(1..=255).contains(&name.chars().count()) {
        return None;
    }
    let name = name.to_ascii_lowercase();
    let amd64 = name.contains("x86_64") || name.contains("amd64");
    let x64 = amd64 || name.contains("x64");
    let arm64 = name.contains("aarch64") || name.contains("arm64");
    let matches = match target {
        "darwin-aarch64" => arm64 && !x64 && name.ends_with(".dmg"),
        "darwin-x86_64" => x64 && !arm64 && name.ends_with(".dmg"),
        "windows-x86_64" => {
            x64 && !arm64 && (name.ends_with(".msi") || name.ends_with("-setup.exe"))
        }
        "linux-x86_64" => {
            amd64 && !arm64 && (name.ends_with(".appimage") || name.ends_with(".deb"))
        }
        _ => false,
    };
    if !matches {
        return None;
    }
    let url = asset["browser_download_url"].as_str()?;
    validate_download_url(url).ok()?;
    Some(UpdateArtifact {
        download_url: url.into(),
        sha256: github_asset_digest(asset),
        signature: None,
    })
}

fn sanitize_notes(value: &Value) -> Option<String> {
    let cleaned: String = value
        .as_str()?
        .chars()
        .filter(|&c| {
            matches!(c, '\n' | '\t')
                || (!c.is_control()
                    && !matches!(c,'\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        })
        .collect();
    let mut notes = flat_core::redact_sensitive_text(&cleaned);
    if let Some((offset, _)) = notes.char_indices().nth(MAX_NOTES_CHARS) {
        notes.truncate(offset);
        notes.push('…');
    }
    (!notes.trim().is_empty()).then_some(notes)
}

fn published_at(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|s| {
            s.len() <= 40
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b":+.-".contains(&b))
        })
        .map(str::to_owned)
}

fn release_version(value: &Value) -> StudioResult<SemVer> {
    value
        .as_str()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| ERR_RESPONSE_INVALID.into())
}

pub fn parse_update_response(body: &Value, target: &str) -> StudioResult<ParsedUpdate> {
    match (body.get("version"), body.get("tag_name")) {
        (Some(value), None) => {
            let version = release_version(value)?;
            Ok(ParsedUpdate {
                prerelease: !version.pre.is_empty(),
                version,
                source: UpdateSource::Manifest,
                release_url: RELEASES_PAGE_URL.into(),
                notes: sanitize_notes(&body["notes"]),
                published_at: published_at(&body["pub_date"]),
                artifact: manifest_artifact(&body["platforms"][target]),
            })
        }
        (None, Some(value)) if body["draft"] != true => {
            let version = release_version(value)?;
            let release_url = body["html_url"]
                .as_str()
                .filter(|url| validate_release_page_url(url).is_ok())
                .unwrap_or(RELEASES_PAGE_URL);
            let artifact = body["assets"]
                .as_array()
                .and_then(|assets| assets.iter().find_map(|a| github_artifact(a, target)));
            Ok(ParsedUpdate {
                prerelease: !version.pre.is_empty() || body["prerelease"] == true,
                version,
                source: UpdateSource::GithubRelease,
                release_url: release_url.into(),
                notes: sanitize_notes(&body["body"]),
                published_at: published_at(&body["published_at"]),
                artifact,
            })
        }
        _ => Err(ERR_RESPONSE_INVALID.into()),
    }
}

pub fn evaluate_update(current: &SemVer, parsed: ParsedUpdate, target: &str) -> UpdateCheck {
    let verified = parsed
        .artifact
        .as_ref()
        .is_some_and(|a| a.sha256.is_some() || a.signature.is_some());
    let available = parsed.version > *current && (!parsed.prerelease || !current.pre.is_empty());
    UpdateCheck {
        result: UpdateCheckResult {
            status: if available {
                UpdateStatus::UpdateAvailable
            } else {
                UpdateStatus::UpToDate
            },
            current_version: current.to_string(),
            latest_version: parsed.version.to_string(),
            source: parsed.source,
            integrity: if verified {
                UpdateIntegrity::Verified
            } else {
                UpdateIntegrity::Unverified
            },
            install_allowed: available && verified,
            notes: parsed.notes,
            published_at: parsed.published_at,
            release_url: parsed.release_url,
            target: target.into(),
            prerelease: parsed.prerelease,
        },
        artifact: parsed.artifact,
    }
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub struct OnAirSnapshot {
    pub recording: bool,
    pub streaming: bool,
    pub multistream: bool,
    pub replay: bool,
    pub virtual_camera: bool,
}

impl OnAirSnapshot {
    pub fn is_on_air(&self) -> bool {
        self.recording || self.streaming || self.multistream || self.replay || self.virtual_camera
    }
}

pub fn install_gate(
    on_air: OnAirSnapshot,
    cached: Option<&UpdateCheck>,
    version: &str,
) -> StudioResult<UpdateInstallPlan> {
    if on_air.is_on_air() {
        return Err(ERR_ON_AIR.into());
    }
    let check = cached.ok_or(ERR_NOT_CHECKED)?;
    let result = &check.result;
    if version
        .parse::<SemVer>()
        .map_err(|_| ERR_VERSION_MISMATCH)?
        .to_string()
        != result.latest_version
    {
        return Err(ERR_VERSION_MISMATCH.into());
    }
    if result.status != UpdateStatus::UpdateAvailable {
        return Err(ERR_NOT_AVAILABLE.into());
    }
    if result.integrity != UpdateIntegrity::Verified {
        return Err(ERR_UNVERIFIED.into());
    }
    let artifact = check.artifact.as_ref().ok_or(ERR_UNVERIFIED)?;
    Ok(UpdateInstallPlan {
        version: result.latest_version.clone(),
        target: result.target.clone(),
        download_url: artifact.download_url.clone(),
        sha256: artifact.sha256.clone(),
        signature: artifact.signature.clone(),
        integrity: result.integrity,
    })
}

fn fetch_update(endpoint: &str, current_version: &str, target: &str) -> StudioResult<UpdateCheck> {
    validate_endpoint_url(endpoint)?;
    let current = current_version.parse()?;
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout_connect(Duration::from_secs(5))
        .timeout(Duration::from_secs(15))
        .build();
    let response = agent
        .get(endpoint)
        .set("Accept", "application/json")
        .set("User-Agent", USER_AGENT)
        .call()
        .map_err(|error| match error {
            ureq::Error::Status(code, _) => err_http(code),
            ureq::Error::Transport(_) => ERR_NETWORK.into(),
        })?;
    let parsed = read_response(response, target)?;
    Ok(evaluate_update(&current, parsed, target))
}

fn read_response(response: ureq::Response, target: &str) -> StudioResult<ParsedUpdate> {
    if response.status() != 200 {
        return Err(err_http(response.status()));
    }
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take(MAX_RESPONSE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ERR_NETWORK)?;
    if bytes.len() > MAX_RESPONSE_BYTES {
        return Err(ERR_RESPONSE_INVALID.into());
    }
    let body = serde_json::from_slice(&bytes).map_err(|_| ERR_RESPONSE_INVALID)?;
    parse_update_response(&body, target)
}

impl StudioEngine {
    pub fn check_for_updates(&self) -> StudioResult<UpdateCheckResult> {
        let endpoint = resolve_endpoint(env::var(UPDATE_ENDPOINT_ENV).ok().as_deref())
            .inspect_err(|_| *lock(&self.updater) = None)?;
        self.check_for_updates_with(&endpoint, env!("CARGO_PKG_VERSION"), &current_target())
    }

    #[doc(hidden)]
    pub fn check_for_updates_with(
        &self,
        endpoint: &str,
        current_version: &str,
        target: &str,
    ) -> StudioResult<UpdateCheckResult> {
        let check = fetch_update(endpoint, current_version, target);
        let mut cache = lock(&self.updater);
        match check {
            Ok(check) => {
                let result = check.result.clone();
                *cache = Some(check);
                Ok(result)
            }
            Err(error) => {
                *cache = None;
                Err(error)
            }
        }
    }

    pub fn on_air_snapshot(&self) -> OnAirSnapshot {
        lock(&self.scene).output.on_air_snapshot()
    }

    pub fn is_on_air(&self) -> bool {
        self.on_air_snapshot().is_on_air()
    }

    pub fn prepare_update_install(&self, version: &str) -> StudioResult<UpdateInstallPlan> {
        let snapshot = self.on_air_snapshot();
        install_gate(snapshot, lock(&self.updater).as_ref(), version)
    }

    pub fn update_release_page_url(&self) -> String {
        lock(&self.updater).as_ref().map_or_else(
            || RELEASES_PAGE_URL.into(),
            |check| check.result.release_url.clone(),
        )
    }

    pub fn open_update_page(&self) -> StudioResult<()> {
        let (program, args) = open_command(env::consts::OS, &self.update_release_page_url())?;
        launch_browser(program, args)
    }
}

pub(crate) fn launch_browser(program: String, args: Vec<String>) -> StudioResult<()> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| ERR_OPEN_FAILED)?;
    // Reap the opener even if the user closes the dialog immediately.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_limit_includes_trailing_json_whitespace() {
        let read = |status, text: &str| {
            read_response(
                ureq::Response::new(status, "Test", text).unwrap(),
                "linux-x86_64",
            )
        };
        let mut body = r#"{"version":"1.0.0"}"#.to_owned();
        body.push_str(&" ".repeat(MAX_RESPONSE_BYTES - body.len()));
        assert!(read(200, &body).is_ok());
        body.push(' ');
        assert_eq!(read(200, &body).unwrap_err(), ERR_RESPONSE_INVALID);
        assert_eq!(read(302, "private").unwrap_err(), err_http(302));
        assert_eq!(read(200, "[]").unwrap_err(), ERR_RESPONSE_INVALID);
    }

    #[test]
    fn cached_plan_tracks_replay_and_is_revoked_by_invalid_override() {
        let engine = StudioEngine::new();
        let body = serde_json::json!({
            "version": "1.0.0",
            "platforms": {"darwin-aarch64": {"url": "https://example.com/app.dmg", "signature": "YQ=="}}
        });
        let target = "darwin-aarch64";
        let parsed = parse_update_response(&body, target).unwrap();
        *lock(&engine.updater) = Some(evaluate_update(&"0.3.0".parse().unwrap(), parsed, target));
        engine.start_replay_buffer().unwrap();
        assert_eq!(
            engine.prepare_update_install("1.0.0").unwrap_err(),
            ERR_ON_AIR
        );
        engine.stop_replay_buffer().unwrap();
        let plan = engine.prepare_update_install("v1.0.0+build").unwrap();
        assert_eq!(plan.version, "1.0.0");
        assert_eq!(plan.signature.as_deref(), Some("YQ=="));
        assert_eq!(
            engine
                .check_for_updates_with("file:///private", "0.3.0", target)
                .unwrap_err(),
            ERR_ENDPOINT_INVALID
        );
        assert_eq!(
            engine.prepare_update_install("1.0.0").unwrap_err(),
            ERR_NOT_CHECKED
        );
    }

    #[test]
    fn github_release_digest_sha256_verifies_update() {
        let lower = "a1".repeat(32);
        let upper = "A1".repeat(32);
        for digest in [
            format!("sha256:{lower}"),
            format!("sha256:{upper}"),
            format!("SHA256:{upper}"),
        ] {
            let asset = serde_json::json!({
                "name": "flat-stream_0.4.0_aarch64.dmg",
                "browser_download_url": "https://github.com/machaniconico/flat-stream/releases/download/v0.4.0/flat-stream_0.4.0_aarch64.dmg",
                "digest": digest
            });
            let artifact = github_artifact(&asset, "darwin-aarch64").expect("artifact");
            assert_eq!(artifact.sha256.as_deref(), Some(lower.as_str()), "{digest}");
            assert_eq!(artifact.signature, None);

            let body = serde_json::json!({
                "tag_name": "v0.4.0",
                "html_url": RELEASES_PAGE_URL,
                "assets": [asset],
                "draft": false,
                "prerelease": false
            });
            let parsed = parse_update_response(&body, "darwin-aarch64").unwrap();
            let check = evaluate_update(&"0.3.0".parse().unwrap(), parsed, "darwin-aarch64");
            assert_eq!(check.result.integrity, UpdateIntegrity::Verified);
            assert!(check.result.install_allowed);
        }
    }

    #[test]
    fn github_release_ignores_mixed_architectures_even_with_valid_digest() {
        for (target, name) in [
            ("windows-x86_64", "app_aarch64_x64.msi"),
            ("linux-x86_64", "app_arm64_amd64.deb"),
            ("darwin-x86_64", "app_arm64_x86_64.dmg"),
            ("darwin-aarch64", "app_aarch64_x64.dmg"),
        ] {
            let body = serde_json::json!({
                "tag_name": "v0.4.0",
                "html_url": RELEASES_PAGE_URL,
                "assets": [{
                    "name": name,
                    "browser_download_url": format!("https://github.com/machaniconico/flat-stream/releases/download/v0.4.0/{name}"),
                    "digest": format!("sha256:{}", "a1".repeat(32))
                }],
                "draft": false,
                "prerelease": false
            });
            let parsed = parse_update_response(&body, target).unwrap();
            assert!(parsed.artifact.is_none(), "{target}");
            let check = evaluate_update(&"0.3.0".parse().unwrap(), parsed, target);
            assert_eq!(
                check.result.integrity,
                UpdateIntegrity::Unverified,
                "{target}"
            );
            assert!(!check.result.install_allowed, "{target}");
        }
    }

    #[test]
    fn github_release_missing_or_malformed_digest_stays_unverified() {
        let valid = "a1".repeat(32);
        let digests = [
            None,
            Some(serde_json::json!(null)),
            Some(serde_json::json!(123)),
            Some(serde_json::json!("")),
            Some(serde_json::json!(format!("sha512:{valid}"))),
            Some(serde_json::json!(format!("sha256:{}", "a".repeat(63)))),
            Some(serde_json::json!(format!("sha256:{}", "a".repeat(65)))),
            Some(serde_json::json!(format!("sha256:{}", "g".repeat(64)))),
            Some(serde_json::json!(format!(" sha256:{valid}"))),
            Some(serde_json::json!(format!("sha256:{valid} "))),
            Some(serde_json::json!(format!("sha256 {valid}"))),
        ];
        for digest in digests {
            let mut asset = serde_json::json!({
                "name": "flat-stream_0.4.0_aarch64.dmg",
                "browser_download_url": "https://github.com/machaniconico/flat-stream/releases/download/v0.4.0/flat-stream_0.4.0_aarch64.dmg"
            });
            if let Some(value) = digest.clone() {
                asset["digest"] = value;
            }
            let artifact = github_artifact(&asset, "darwin-aarch64").expect("artifact");
            assert_eq!(artifact.sha256, None, "{digest:?}");

            let body = serde_json::json!({
                "tag_name": "v0.4.0",
                "html_url": RELEASES_PAGE_URL,
                "assets": [asset],
                "draft": false,
                "prerelease": false
            });
            let parsed = parse_update_response(&body, "darwin-aarch64").unwrap();
            let check = evaluate_update(&"0.3.0".parse().unwrap(), parsed, "darwin-aarch64");
            assert_eq!(check.result.integrity, UpdateIntegrity::Unverified);
            assert!(!check.result.install_allowed);
        }
    }
}
