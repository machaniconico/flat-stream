use crate::engine::{err, lock, StudioEngine, StudioResult};
use std::{
    fs,
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use tauri::Url;

struct Model {
    id: &'static str,
    label: &'static str,
    size: u64,
    bounds: (u64, u64),
}

const CATALOG: [Model; 4] = [
    Model {
        id: "tiny",
        label: "軽量・高速",
        size: 77_691_713,
        bounds: (70_000_000, 85_000_000),
    },
    Model {
        id: "base",
        label: "速度と精度のバランス",
        size: 147_951_465,
        bounds: (135_000_000, 160_000_000),
    },
    Model {
        id: "small",
        label: "精度重視",
        size: 487_601_967,
        bounds: (450_000_000, 520_000_000),
    },
    Model {
        id: "medium",
        label: "高精度・高負荷",
        size: 1_533_774_781,
        bounds: (1_450_000_000, 1_650_000_000),
    },
];

fn lookup(id: &str) -> StudioResult<&'static Model> {
    CATALOG
        .iter()
        .find(|m| m.id == id)
        .ok_or_else(|| "Unknown Whisper model".into())
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WhisperModelInfo {
    pub id: String,
    pub label: String,
    pub file_name: String,
    pub size_bytes: u64,
    pub installed: bool,
    pub model_path: Option<String>,
    pub installed_bytes: Option<u64>,
    pub downloading: bool,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
}

pub(crate) fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    meta.is_symlink()
}

impl Model {
    fn file_name(&self) -> String {
        format!("ggml-{}.bin", self.id)
    }

    fn info(&self, path: &Path, progress: Option<&(u64, Option<u64>)>) -> WhisperModelInfo {
        let installed_bytes = path
            .symlink_metadata()
            .ok()
            .filter(|m| {
                m.is_file() && !is_link(m) && (self.bounds.0..=self.bounds.1).contains(&m.len())
            })
            .map(|m| m.len());
        let (downloaded_bytes, total_bytes) = progress.copied().unwrap_or_default();
        WhisperModelInfo {
            id: self.id.into(),
            label: self.label.into(),
            file_name: self.file_name(),
            size_bytes: self.size,
            installed: installed_bytes.is_some(),
            model_path: installed_bytes.map(|_| path.to_string_lossy().into_owned()),
            installed_bytes,
            downloading: progress.is_some(),
            downloaded_bytes,
            total_bytes,
        }
    }
}

const MAX_REDIRECTS: usize = 5;
const HOSTS: &[&str] = &[
    "huggingface.co",
    "cdn-lfs.huggingface.co",
    "cdn-lfs-us-1.huggingface.co",
    "cdn-lfs-eu-1.huggingface.co",
    "cdn-lfs.hf.co",
    "cdn-lfs-us-1.hf.co",
    "cdn-lfs-eu-1.hf.co",
    "cas-bridge.xethub.hf.co",
    "transfer.xethub.hf.co",
    "cas-server.xethub.hf.co",
];

fn check_raw(raw: &str) -> StudioResult<()> {
    if raw.is_empty()
        || raw.len() > 16384
        || raw
            .chars()
            .any(|c| c == '\\' || c.is_control() || c.is_whitespace())
    {
        return Err("Invalid model URL".into());
    }
    Ok(())
}

pub fn validate_whisper_download_url(raw: &str) -> StudioResult<Url> {
    check_raw(raw)?;
    let url = Url::parse(raw).map_err(err)?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.port_or_known_default() != Some(443)
        || !url.host_str().is_some_and(|h| HOSTS.contains(&h))
    {
        return Err("Unapproved model URL".into());
    }
    Ok(url)
}

#[doc(hidden)]
pub struct TransportResponse {
    pub status: u16,
    pub location: Option<String>,
    pub content_length: Option<u64>,
    pub body: Box<dyn Read + Send>,
}

fn fetch_model(agent: &ureq::Agent, url: &str) -> StudioResult<TransportResponse> {
    let response = agent
        .get(url)
        .call()
        .map_err(|_| "モデルの取得に失敗しました")?;
    let lengths = response.all("Content-Length");
    let content_length = match lengths.as_slice() {
        [] => None,
        [value] if value.bytes().all(|b| b.is_ascii_digit()) => Some(value.parse().map_err(err)?),
        _ => return Err("Invalid Content-Length".into()),
    };
    Ok(TransportResponse {
        status: response.status(),
        location: response.header("Location").map(str::to_owned),
        content_length,
        body: response.into_reader(),
    })
}

fn follow_redirects(
    model: &Model,
    mut fetch: impl FnMut(&str) -> StudioResult<TransportResponse>,
) -> StudioResult<TransportResponse> {
    let mut url = validate_whisper_download_url(&format!(
        "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/{}",
        model.file_name()
    ))?;
    for hop in 0..=MAX_REDIRECTS {
        let response = fetch(url.as_str())?;
        match response.status {
            200 => return Ok(response),
            301 | 302 | 303 | 307 | 308 if hop < MAX_REDIRECTS => {
                let location = response.location.ok_or("Missing redirect location")?;
                check_raw(&location)?;
                url = validate_whisper_download_url(url.join(&location).map_err(err)?.as_str())?;
            }
            _ => {
                return Err(format!(
                    "Unexpected model response HTTP {}",
                    response.status
                ))
            }
        }
    }
    Err("Too many redirects".into())
}

impl StudioEngine {
    pub fn set_whisper_models_dir(&self, dir: PathBuf) {
        let _ = self.models_dir.set(dir);
    }

    fn models_dir(&self) -> StudioResult<&Path> {
        let dir = self
            .models_dir
            .get()
            .ok_or("Models directory unavailable")?;
        if dir
            .symlink_metadata()
            .is_err_and(|e| e.kind() == ErrorKind::NotFound)
        {
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            builder.recursive(true).create(dir).map_err(err)?;
        }
        let meta = dir.symlink_metadata().map_err(err)?;
        if !meta.is_dir() || is_link(&meta) {
            return Err("Invalid models directory".into());
        }
        Ok(dir)
    }

    pub fn list_whisper_models(&self) -> StudioResult<Vec<WhisperModelInfo>> {
        let dir = self.models_dir()?;
        let manager = lock(&self.whisper);
        Ok(CATALOG
            .iter()
            .map(|m| {
                let target = dir.join(m.file_name());
                m.info(&target, manager.downloads.get(&target))
            })
            .collect())
    }

    pub fn delete_whisper_model(&self, model_id: &str) -> StudioResult<WhisperModelInfo> {
        let model = lookup(model_id)?;
        let target = self.models_dir()?.join(model.file_name());
        let manager = lock(&self.whisper);
        let meta = target.symlink_metadata().map_err(err)?;
        if is_link(&meta)
            || !meta.is_file()
            || manager.downloads.contains_key(&target)
            || manager.using_model(&target)
        {
            return Err("使用中または無効なモデルは削除できません".into());
        }
        fs::remove_file(&target).map_err(err)?;
        Ok(model.info(&target, None))
    }

    pub fn download_whisper_model(&self, model_id: &str) -> StudioResult<WhisperModelInfo> {
        let model = lookup(model_id)?;
        let agent = ureq::AgentBuilder::new()
            .redirects(0)
            .try_proxy_from_env(false)
            .timeout_connect(Duration::from_secs(15))
            .timeout_read(Duration::from_secs(30))
            .build();
        self.download_model(model, model.bounds, |url| fetch_model(&agent, url))
    }

    #[doc(hidden)]
    pub fn download_whisper_model_with_for_test(
        &self,
        model_id: &str,
        bounds: (u64, u64),
        fetch: impl FnMut(&str) -> StudioResult<TransportResponse>,
    ) -> StudioResult<WhisperModelInfo> {
        self.download_model(lookup(model_id)?, bounds, fetch)
    }

    fn download_model(
        &self,
        model: &Model,
        bounds: (u64, u64),
        fetch: impl FnMut(&str) -> StudioResult<TransportResponse>,
    ) -> StudioResult<WhisperModelInfo> {
        let target = self.models_dir()?.join(model.file_name());
        {
            let mut manager = lock(&self.whisper);
            if manager.downloads.contains_key(&target)
                || manager.using_model(&target)
                || !target
                    .symlink_metadata()
                    .is_err_and(|e| e.kind() == ErrorKind::NotFound)
            {
                return Err("Model already exists or is busy".into());
            }
            manager.downloads.insert(target.clone(), (0, None));
        }
        // Reserve the path across network reads, but only lock for progress and publication.
        let staged =
            follow_redirects(model, fetch).and_then(|r| self.stage_model(&target, bounds, r));
        let mut manager = lock(&self.whisper);
        manager.downloads.remove(&target);
        let temp = staged?;
        self.models_dir()?;
        temp.persist_noclobber(&target).map_err(|e| err(e.error))?;
        Ok(model.info(&target, None))
    }

    fn stage_model(
        &self,
        target: &Path,
        (min, max): (u64, u64),
        response: TransportResponse,
    ) -> StudioResult<tempfile::NamedTempFile> {
        let total = response.content_length;
        if total.is_some_and(|n| !(min..=max).contains(&n)) {
            return Err("Invalid model size".into());
        }
        let mut temp = tempfile::Builder::new()
            .prefix(".ggml-download-")
            .suffix(".part")
            .tempfile_in(self.models_dir()?)
            .map_err(err)?;
        let mut reader = response.body.take(max.saturating_add(1));
        let mut buf = vec![0; 65536];
        let mut received = 0;
        loop {
            if let Some(progress) = lock(&self.whisper).downloads.get_mut(target) {
                *progress = (received, total);
            }
            let n = reader.read(&mut buf).map_err(err)?;
            if n == 0 {
                break;
            }
            received += n as u64;
            if received > max || total.is_some_and(|len| received > len) {
                return Err("Oversized model".into());
            }
            temp.write_all(&buf[..n]).map_err(err)?;
        }
        if received < min || total.is_some_and(|len| received != len) {
            return Err("Incomplete model".into());
        }
        temp.as_file().sync_all().map_err(err)?;
        Ok(temp)
    }
}
