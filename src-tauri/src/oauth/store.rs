use super::*;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read, Write},
    path::Path,
};

const LIMIT: u64 = 65536;
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Client {
    pub client_id: String,
    pub client_secret: Option<String>,
    pub redirect_port: Option<u16>,
}
impl Client {
    pub fn valid(&self) -> bool {
        (1..=256).contains(&self.client_id.len())
            && self
                .client_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            && self.client_secret.as_ref().is_none_or(|s| graphic(s, 512))
            && self.redirect_port.is_none_or(|p| p >= 1024)
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Session {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at_ms: u64,
    pub scopes: Vec<String>,
    pub account_id: String,
    pub account_name: String,
    pub validated_at_ms: u64,
}
impl Session {
    pub fn valid_identity(&self, p: OAuthProvider) -> bool {
        let id = &self.account_id;
        let name = &self.account_name;
        match p {
            Youtube => {
                (3..=128).contains(&id.len())
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
                    && name.chars().count() <= 100
                    && !name.chars().any(char::is_control)
            }
            Twitch => {
                (1..=32).contains(&id.len())
                    && id.bytes().all(|b| b.is_ascii_digit())
                    && (1..=32).contains(&name.len())
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            }
        }
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Account {
    pub client: Client,
    pub session: Option<Session>,
}
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Credentials {
    version: u8,
    pub accounts: BTreeMap<OAuthProvider, Account>,
}
impl Default for Credentials {
    fn default() -> Self {
        Self {
            version: 1,
            accounts: BTreeMap::new(),
        }
    }
}

fn path(root: &Path) -> io::Result<PathBuf> {
    let dir = root.join("oauth");
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    builder.mode(0o700);
    builder.recursive(true).create(&dir)?;
    if !dir.symlink_metadata()?.is_dir() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    #[cfg(unix)]
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    let file = dir.join("credentials.json");
    match file.symlink_metadata() {
        Ok(m) if m.is_file() =>
        {
            #[cfg(unix)]
            if m.permissions().mode() & 0o777 != 0o600 {
                fs::set_permissions(&file, fs::Permissions::from_mode(0o600))?;
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        _ => return Err(io::ErrorKind::InvalidData.into()),
    }
    Ok(file)
}

impl Credentials {
    pub fn load(root: &Path) -> Option<Self> {
        let mut bytes = Vec::new();
        File::open(path(root).ok()?)
            .ok()?
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() as u64 > LIMIT {
            return None;
        }
        let value: Self = serde_json::from_slice(&bytes).ok()?;
        if value.version != 1 {
            return None;
        }
        for (&p, a) in &value.accounts {
            if !a.client.valid() {
                return None;
            }
            if let Some(s) = &a.session {
                if !s.valid_identity(p)
                    || !graphic(&s.access_token, 4096)
                    || s.refresh_token.as_ref().is_some_and(|s| !graphic(s, 4096))
                    || !s.scopes.contains(&production_endpoints(p).scope)
                {
                    return None;
                }
            }
        }
        Some(value)
    }
    pub fn save(&self, root: Option<&PathBuf>) -> StudioResult<()> {
        let file = path(root.ok_or(STORE)?).map_err(|_| STORE)?;
        let bytes = serde_json::to_vec(self).map_err(|_| STORE)?;
        if bytes.len() as u64 > LIMIT {
            return Err(STORE.into());
        }
        let mut temp =
            tempfile::NamedTempFile::new_in(file.parent().ok_or(STORE)?).map_err(|_| STORE)?;
        #[cfg(unix)]
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|_| STORE)?;
        temp.write_all(&bytes).map_err(|_| STORE)?;
        temp.as_file().sync_all().map_err(|_| STORE)?;
        temp.persist(file).map_err(|_| STORE)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_secret_is_retained_only_for_the_same_client() {
        let dir = tempfile::tempdir().unwrap();
        let manager = OAuthManager::new();
        manager.set_store_dir(dir.path().to_owned()).unwrap();
        let save = |id: &str, secret: Option<&str>| {
            manager
                .set_client(OAuthClientRequest {
                    provider: Twitch,
                    client_id: id.into(),
                    client_secret: secret.map(String::from),
                    redirect_port: None,
                })
                .unwrap()
                .accounts[1]
                .client_secret_set
        };
        assert!(save("first", Some("secret")));
        assert!(save("first", None));
        assert!(!save("second", None));
        assert!(save("second", Some("replacement")));
        assert!(!save("second", Some("")));
        assert_eq!(manager.begin_login(Twitch).unwrap_err(), INVALID);
    }
}
