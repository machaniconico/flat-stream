#![forbid(unsafe_code)]

//! Metadata-only discovery. Directory identities detect observed replacements;
//! path-based std operations still require stable ancestry during each operation.
use flat_core::{
    audio_plugin_protocol::valid_id, privacy::redact_user_profile_paths, AudioPluginFormat,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs::{self, Metadata},
    path::{Component, Path, PathBuf, MAIN_SEPARATOR_STR},
};
use AudioPluginFormat::{Clap, Vst2, Vst3};

pub const MAX_AUDIO_PLUGIN_SCAN_ROOTS: usize = 32;
pub const MAX_AUDIO_PLUGIN_SCAN_DEPTH: usize = 8;
pub const MAX_AUDIO_PLUGIN_SCAN_ENTRIES: usize = 4096;
pub const MAX_DISCOVERED_AUDIO_PLUGINS: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioPluginScanPlatform {
    Windows,
    MacOs,
    Linux,
    Unsupported,
}

impl AudioPluginScanPlatform {
    pub fn current() -> Self {
        match std::env::consts::OS {
            "windows" => Self::Windows,
            "macos" => Self::MacOs,
            "linux" => Self::Linux,
            _ => Self::Unsupported,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioPluginScanRoot {
    pub format: AudioPluginFormat,
    pub path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DiscoveredAudioPlugin {
    pub plugin_id: String,
    pub name: String,
    #[serde(deserialize_with = "discovered_format")]
    pub format: AudioPluginFormat,
}

fn discovered_format<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<AudioPluginFormat, D::Error> {
    match AudioPluginFormat::deserialize(d)? {
        Vst2 => Err(serde::de::Error::custom("invalid discovery format")),
        format => Ok(format),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AudioPluginCatalog {
    pub available: bool,
    pub scanned: bool,
    pub truncated: bool,
    pub plugins: Vec<DiscoveredAudioPlugin>,
}

pub fn standard_audio_plugin_scan_roots(
    platform: AudioPluginScanPlatform,
    home: Option<&Path>,
    common_program_files: Option<&Path>,
    local_app_data: Option<&Path>,
) -> Vec<AudioPluginScanRoot> {
    use AudioPluginScanPlatform::*;
    let system = Path::new(MAIN_SEPARATOR_STR);
    let home = home.filter(|p| p.is_absolute());
    let mut roots = Vec::new();
    let mut add = |format, path| roots.push(AudioPluginScanRoot { format, path });
    match platform {
        Windows => {
            let local = local_app_data
                .filter(|p| p.is_absolute())
                .map(|p| p.join("Programs").join("Common"));
            for base in common_program_files
                .filter(|p| p.is_absolute())
                .into_iter()
                .chain(local.as_deref())
            {
                add(Vst3, base.join("VST3"));
                add(Clap, base.join("CLAP"));
            }
        }
        MacOs => {
            for base in std::iter::once(system).chain(home) {
                let dir = base.join("Library").join("Audio").join("Plug-Ins");
                add(Vst3, dir.join("VST3"));
                add(Clap, dir.join("CLAP"));
            }
        }
        Linux => {
            for (format, folder) in [(Vst3, "vst3"), (Clap, "clap")] {
                let usr = system.join("usr");
                add(format, usr.join("lib").join(folder));
                add(format, usr.join("local").join("lib").join(folder));
                if let Some(base) = home {
                    add(format, base.join(format!(".{folder}")));
                }
            }
        }
        Unsupported => {}
    }
    roots
}

pub fn safe_plugin_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.trim_matches(' ') == name
        && !name.contains(['/', '\\', ':', '%'])
        && !name
            .chars()
            .any(|c| c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
        && redact_user_profile_paths(name) == name
}

pub fn is_link(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

pub fn same_entry(a: &Metadata, b: &Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (a.dev(), a.ino()) == (b.dev(), b.ino())
    }
    #[cfg(not(unix))]
    {
        a.created().ok() == b.created().ok()
    }
}

pub fn normalized_directory(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let mut normalized = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => return None,
            Component::CurDir => continue,
            Component::Prefix(p)
                if matches!(
                    p.kind(),
                    std::path::Prefix::DeviceNS(_) | std::path::Prefix::Verbatim(_)
                ) =>
            {
                return None
            }
            _ => normalized.push(part),
        }
    }
    Some(normalized)
}

/// Shared with the desktop cache. Check from the anchor down, never stat a
/// descendant after finding an invalid parent.
pub struct CheckedDirectory(Vec<(PathBuf, Metadata)>);

impl CheckedDirectory {
    pub fn inspect(path: &Path) -> Option<Self> {
        let mut checked = Self(Vec::new());
        for part in path
            .ancestors()
            .filter(|p| p.has_root())
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
        {
            checked.push(part, part.symlink_metadata().ok()?)?;
        }
        (!checked.0.is_empty()).then_some(checked)
    }

    fn push(&mut self, path: &Path, meta: Metadata) -> Option<()> {
        if is_link(&meta) || !meta.is_dir() {
            return None;
        }
        self.0.push((path.to_owned(), meta));
        Some(())
    }

    /// Extend an already verified chain after a cache subdirectory was found or created.
    pub fn descend(&mut self, path: &Path) -> Option<()> {
        if path.parent()? != self.0.last()?.0 || !self.unchanged() {
            return None;
        }
        self.push(path, path.symlink_metadata().ok()?)
    }

    pub fn unchanged(&self) -> bool {
        self.0.iter().all(|(path, old)| {
            path.symlink_metadata()
                .is_ok_and(|m| !is_link(&m) && m.is_dir() && same_entry(old, &m))
        })
    }
}

struct Scan {
    platform: AudioPluginScanPlatform,
    catalog: AudioPluginCatalog,
    remaining: usize,
    seen: HashSet<PathBuf>,
}

impl Scan {
    fn add_candidate(
        &mut self,
        token: &str,
        root_index: usize,
        rel: &str,
        stem: &str,
        format: AudioPluginFormat,
    ) {
        let key = format!("{token}:{root_index}:{}", rel.to_ascii_lowercase());
        let hash = key.bytes().fold(0xcbf29ce484222325_u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
        });
        let base = format!("{token}-{hash:016x}");
        let mut plugin_id = base.clone();
        let mut suffix = 1;
        while self
            .catalog
            .plugins
            .iter()
            .any(|p| p.plugin_id == plugin_id)
        {
            suffix += 1;
            plugin_id = format!("{base}-{suffix}");
        }
        if valid_id(&plugin_id, 128) {
            let stem = stem.trim_matches(' ');
            let name = if safe_plugin_name(stem) {
                stem.to_owned()
            } else {
                plugin_id.clone()
            };
            self.catalog.plugins.push(DiscoveredAudioPlugin {
                plugin_id,
                name,
                format,
            });
        }
    }

    // false propagates a global cutoff through every level of the walk.
    fn walk(
        &mut self,
        dir: &Path,
        ancestry: &mut CheckedDirectory,
        root_index: usize,
        format: AudioPluginFormat,
        relative: &str,
        depth: usize,
    ) -> bool {
        if !ancestry.unchanged() {
            return true;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return true;
        };
        let mut names = Vec::new();
        let mut failed = false;
        for item in entries {
            self.remaining -= 1;
            if self.remaining == 0 {
                self.catalog.truncated = true;
                return false;
            }
            match item {
                Err(_) => failed = true,
                Ok(entry) => {
                    if let Ok(name) = entry.file_name().into_string() {
                        names.push(name);
                    }
                }
            }
        }
        if failed || !ancestry.unchanged() {
            return true;
        }
        names.sort_unstable();
        for name in names {
            if !ancestry.unchanged() {
                break;
            }
            let path = dir.join(&name);
            let Ok(meta) = path.symlink_metadata() else {
                continue;
            };
            if is_link(&meta) || !(meta.is_file() || meta.is_dir()) {
                continue;
            }
            let rel = format!("{relative}{name}");
            let lower = name.to_ascii_lowercase();
            if lower.ends_with(".vst3") || lower.ends_with(".clap") {
                let token = if format == Vst3 { "vst3" } else { "clap" };
                if name.len() == 5
                    || !lower.ends_with(token)
                    || (meta.is_dir()
                        && format == Clap
                        && self.platform != AudioPluginScanPlatform::MacOs)
                    || !ancestry.unchanged()
                    || !path.symlink_metadata().is_ok_and(|m| {
                        !is_link(&m) && m.file_type() == meta.file_type() && same_entry(&meta, &m)
                    })
                    || !self.seen.insert(path)
                {
                    continue;
                }
                if self.catalog.plugins.len() == MAX_DISCOVERED_AUDIO_PLUGINS {
                    self.catalog.truncated = true;
                    return false;
                }
                self.add_candidate(token, root_index, &rel, &name[..name.len() - 5], format);
            } else if meta.is_dir() {
                if depth == MAX_AUDIO_PLUGIN_SCAN_DEPTH {
                    self.catalog.truncated = true;
                    continue;
                }
                ancestry.0.push((path.clone(), meta));
                let proceed = self.walk(
                    &path,
                    ancestry,
                    root_index,
                    format,
                    &format!("{rel}/"),
                    depth + 1,
                );
                ancestry.0.pop();
                if !proceed {
                    return false;
                }
            }
        }
        true
    }
}

pub fn scan_audio_plugin_roots(
    platform: AudioPluginScanPlatform,
    roots: &[AudioPluginScanRoot],
) -> AudioPluginCatalog {
    let available = platform != AudioPluginScanPlatform::Unsupported;
    let catalog = AudioPluginCatalog {
        available,
        scanned: available,
        truncated: available && roots.len() > MAX_AUDIO_PLUGIN_SCAN_ROOTS,
        plugins: vec![],
    };
    if !available {
        return catalog;
    }
    let mut scan = Scan {
        platform,
        catalog,
        remaining: MAX_AUDIO_PLUGIN_SCAN_ENTRIES,
        seen: HashSet::new(),
    };
    let mut visited = Vec::new();
    for (index, root) in roots.iter().take(MAX_AUDIO_PLUGIN_SCAN_ROOTS).enumerate() {
        if root.format == Vst2
            || root
                .path
                .components()
                .filter(|c| matches!(c, Component::Normal(_)))
                .take(65)
                .count()
                > 64
        {
            continue;
        }
        let Some(path) = normalized_directory(&root.path) else {
            continue;
        };
        let key = (root.format, path.clone());
        if visited.contains(&key) {
            continue;
        }
        visited.push(key);
        let Some(mut ancestry) = CheckedDirectory::inspect(&path) else {
            continue;
        };
        if !scan.walk(&path, &mut ancestry, index, root.format, "", 1) {
            break;
        }
    }
    scan.catalog
}
