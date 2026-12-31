#![forbid(unsafe_code)]

use super::{StudioEngine, StudioResult};
use flat_audio::{
    scan_audio_plugin_roots, standard_audio_plugin_scan_roots,
    vst_scan::{is_link, normalized_directory, safe_plugin_name, same_entry, CheckedDirectory},
    AudioPluginCatalog, AudioPluginScanPlatform as Platform, AudioPluginScanRoot,
    DiscoveredAudioPlugin, MAX_DISCOVERED_AUDIO_PLUGINS,
};
use flat_core::{audio_plugin_protocol::valid_id, AudioPluginFormat};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    env,
    fs::{self, OpenOptions},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
    sync::{Mutex, TryLockError},
};
use tempfile::NamedTempFile;

const FILE: &str = "audio-plugin-catalog-v1.json";
const MAX_BYTES: u64 = 262144;
const FAILED: &str = "Audio plugin discovery failed";

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Snapshot {
    schema_version: u8,
    catalog: AudioPluginCatalog,
}

fn valid_row(row: &DiscoveredAudioPlugin) -> bool {
    let prefix = match row.format {
        AudioPluginFormat::Vst3 => "vst3-",
        AudioPluginFormat::Clap => "clap-",
        AudioPluginFormat::Vst2 => return false,
    };
    let Some(rest) = row.plugin_id.strip_prefix(prefix) else {
        return false;
    };
    let (hash, suffix) = match rest.split_once('-') {
        Some((hash, n)) => (
            hash,
            !n.starts_with('0')
                && n.bytes().all(|b| b.is_ascii_digit())
                && n.parse::<usize>()
                    .is_ok_and(|v| (2..=MAX_DISCOVERED_AUDIO_PLUGINS).contains(&v)),
        ),
        None => (rest, true),
    };
    suffix
        && hash.len() == 16
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && valid_id(&row.plugin_id, 128)
        && safe_plugin_name(&row.name)
}

impl Snapshot {
    fn valid(&self) -> bool {
        let mut ids = HashSet::new();
        self.schema_version == 1
            && self.catalog.available
            && self.catalog.scanned
            && self.catalog.plugins.len() <= MAX_DISCOVERED_AUDIO_PLUGINS
            && self
                .catalog
                .plugins
                .iter()
                .all(|row| valid_row(row) && ids.insert(&row.plugin_id))
    }
}

fn read_cache(dir: &Path) -> Option<AudioPluginCatalog> {
    let ancestry = CheckedDirectory::inspect(dir)?;
    let path = dir.join(FILE);
    let before = path.symlink_metadata().ok()?;
    if is_link(&before) || !before.is_file() || before.len() > MAX_BYTES || !ancestry.unchanged() {
        return None;
    }
    let mut options = OpenOptions::new();
    options.read(true);
    // O_NOFOLLOW | O_NONBLOCK (no libc dependency).
    #[cfg(target_os = "linux")]
    {
        let flags = match env::consts::ARCH {
            "arm" | "aarch64" | "powerpc" | "powerpc64" | "m68k" => 0x8000 | 0x800,
            "mips" | "mips64" | "mips32r6" | "mips64r6" => 0x20000 | 0x80,
            "sparc" | "sparc64" => 0x20000 | 0x4000,
            _ => 0x20000 | 0x800,
        };
        std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, flags);
    }
    #[cfg(target_os = "macos")]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, 0x100 | 0x4);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::custom_flags(&mut options, 0x00200000); // FILE_FLAG_OPEN_REPARSE_POINT
    let file = options.open(path).ok()?;
    let meta = file.metadata().ok()?;
    if is_link(&meta)
        || !meta.is_file()
        || !same_entry(&before, &meta)
        || meta.len() != before.len()
    {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 != meta.len() || !ancestry.unchanged() {
        return None;
    }
    let snapshot: Snapshot = serde_json::from_slice(&bytes).ok()?;
    // Derived structs also accept positional arrays. Require the exact object
    // shape in addition to the typed decoder's duplicate/unknown-field checks.
    if !snapshot.valid()
        || serde_json::from_slice::<serde_json::Value>(&bytes).ok()?
            != serde_json::to_value(&snapshot).ok()?
    {
        return None;
    }
    Some(snapshot.catalog)
}

fn cache_directory(dir: &Path) -> Option<CheckedDirectory> {
    let mut parts = dir
        .ancestors()
        .filter(|p| p.has_root())
        .collect::<Vec<_>>()
        .into_iter()
        .rev();
    let mut checked = CheckedDirectory::inspect(parts.next()?)?;
    for path in parts {
        if !checked.unchanged() {
            return None;
        }
        match path.symlink_metadata() {
            Ok(m) if !is_link(&m) && m.is_dir() => {}
            Err(e) if e.kind() == ErrorKind::NotFound && checked.unchanged() => {
                fs::create_dir(path).ok()?
            }
            _ => return None,
        }
        checked.descend(path)?;
    }
    Some(checked)
}

fn replaceable(path: &Path) -> bool {
    match path.symlink_metadata() {
        Ok(m) => m.is_file() && !is_link(&m),
        Err(e) => e.kind() == ErrorKind::NotFound,
    }
}

fn write_cache(dir: &Path, snapshot: &Snapshot) -> Option<()> {
    let bytes = serde_json::to_vec(snapshot).ok()?;
    if bytes.len() as u64 > MAX_BYTES {
        return None;
    }
    let ancestry = cache_directory(dir)?;
    let path = dir.join(FILE);
    if !replaceable(&path) || !ancestry.unchanged() {
        return None;
    }
    let mut temp = NamedTempFile::new_in(dir).ok()?;
    temp.write_all(&bytes).ok()?;
    temp.flush().ok()?;
    temp.as_file().sync_all().ok()?;
    if !ancestry.unchanged() || !replaceable(&path) {
        return None;
    }
    let meta = temp.path().symlink_metadata().ok()?;
    if is_link(&meta) || !meta.is_file() || !same_entry(&meta, &temp.as_file().metadata().ok()?) {
        return None;
    }
    temp.persist(path).ok()?;
    Some(())
}

struct State {
    platform: Platform,
    roots: Vec<AudioPluginScanRoot>,
    cache: Option<PathBuf>,
    catalog: Option<AudioPluginCatalog>,
}

#[cfg(test)]
struct Gate {
    paused: std::sync::mpsc::Sender<()>,
    release: std::sync::mpsc::Receiver<()>,
}

pub(super) struct Discovery {
    operation: Mutex<State>,
    reservation: Mutex<()>,
    #[cfg(test)]
    gate: Mutex<Option<Gate>>,
}

impl Default for Discovery {
    fn default() -> Self {
        let platform = Platform::current();
        let base = |key: &str| env::var_os(key).map(PathBuf::from);
        let roots = standard_audio_plugin_scan_roots(
            platform,
            base("HOME").as_deref(),
            base("CommonProgramFiles").as_deref(),
            base("LocalAppData").as_deref(),
        );
        Self {
            operation: Mutex::new(State {
                platform,
                roots,
                cache: None,
                catalog: None,
            }),
            reservation: Mutex::new(()),
            #[cfg(test)]
            gate: Mutex::default(),
        }
    }
}

impl StudioEngine {
    pub(crate) fn set_audio_plugin_cache_dir(&self, dir: Option<PathBuf>) {
        let mut state = super::lock(&self.discovery.operation);
        state.cache = dir.as_deref().and_then(normalized_directory);
        state.catalog = None;
    }

    pub fn configure_audio_plugin_scan(
        &self,
        platform: Platform,
        roots: Vec<AudioPluginScanRoot>,
        cache_dir: Option<PathBuf>,
    ) {
        *super::lock(&self.discovery.operation) = State {
            platform,
            roots,
            cache: cache_dir.as_deref().and_then(normalized_directory),
            catalog: None,
        };
    }

    pub fn get_discovered_audio_plugins(&self) -> StudioResult<AudioPluginCatalog> {
        let mut state = super::lock(&self.discovery.operation);
        let State {
            platform,
            cache,
            catalog,
            ..
        } = &mut *state;
        let available = *platform != Platform::Unsupported;
        Ok(catalog
            .get_or_insert_with(|| {
                if available {
                    if let Some(saved) = cache.as_deref().and_then(read_cache) {
                        return saved;
                    }
                }
                AudioPluginCatalog {
                    available,
                    scanned: false,
                    truncated: false,
                    plugins: vec![],
                }
            })
            .clone())
    }

    pub fn scan_audio_plugins(&self) -> StudioResult<AudioPluginCatalog> {
        let _reserved = match self.discovery.reservation.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::WouldBlock) => {
                return Err("Audio plugin scan already in progress".into())
            }
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
        };
        let mut state = super::lock(&self.discovery.operation);
        #[cfg(test)]
        if let Some(gate) = self.discovery.gate.lock().unwrap().take() {
            gate.paused.send(()).map_err(|_| FAILED)?;
            gate.release
                .recv_timeout(std::time::Duration::from_secs(15))
                .map_err(|_| FAILED)?;
        }
        let snapshot = Snapshot {
            schema_version: 1,
            catalog: scan_audio_plugin_roots(state.platform, &state.roots),
        };
        if state.platform != Platform::Unsupported {
            if !snapshot.valid() {
                return Err(FAILED.into());
            }
            if let Some(dir) = &state.cache {
                let _ = write_cache(dir, &snapshot);
            }
        }
        state.catalog = Some(snapshot.catalog.clone());
        Ok(snapshot.catalog)
    }
}

#[test]
fn concurrent_rescan_rejects_busy_and_recovers_after_release() {
    use std::{
        sync::{mpsc::channel, Arc},
        thread,
        time::Duration,
    };
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let root = base.join("plugins");
    let cache = base.join("cache");
    fs::create_dir(&root).unwrap();
    let engine = Arc::new(StudioEngine::new());
    engine.configure_audio_plugin_scan(
        Platform::Linux,
        vec![AudioPluginScanRoot {
            format: AudioPluginFormat::Vst3,
            path: root.clone(),
        }],
        Some(cache.clone()),
    );
    fs::write(root.join("First.vst3"), []).unwrap();
    engine.scan_audio_plugins().unwrap();
    let seeded = fs::read(cache.join(FILE)).unwrap();
    fs::rename(root.join("First.vst3"), root.join("Second.vst3")).unwrap();
    let (paused, ready) = channel();
    let (resume, release) = channel();
    *engine.discovery.gate.lock().unwrap() = Some(Gate { paused, release });
    let worker = engine.clone();
    let first = thread::spawn(move || worker.scan_audio_plugins());
    let timeout = Duration::from_secs(5);
    let waiting = ready.recv_timeout(timeout);
    let (send, recv) = channel();
    let worker = engine.clone();
    let second = thread::spawn(move || send.send(worker.scan_audio_plugins()));
    let busy = recv.recv_timeout(timeout);
    let during = fs::read(cache.join(FILE));
    // Release and join both workers before any assertion, including timeouts.
    let _ = resume.send(());
    let result = first.join();
    let other = second.join();
    waiting.unwrap();
    other.unwrap().unwrap();
    assert_eq!(
        busy.unwrap(),
        Err("Audio plugin scan already in progress".into())
    );
    assert_eq!(during.unwrap(), seeded);
    assert_eq!(result.unwrap().unwrap().plugins[0].name, "Second");
    fs::rename(root.join("Second.vst3"), root.join("Third.vst3")).unwrap();
    let latest = engine.scan_audio_plugins().unwrap();
    assert_eq!(latest.plugins[0].name, "Third");
    assert_eq!(engine.get_discovered_audio_plugins().unwrap(), latest);
    assert_eq!(read_cache(&cache).unwrap(), latest);
}
