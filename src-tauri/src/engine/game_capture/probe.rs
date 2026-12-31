#![forbid(unsafe_code)]
use flat_core::game_capture::{vulkan_layer_library_path, VulkanLayerStatus as Status};
pub struct VulkanLayerProbeFile {
    pub bytes: Vec<u8>,
    pub canonical_path: String,
    pub regular: bool,
    pub reparse: bool,
    pub machine_bits: Option<u16>,
    pub identity_matches: bool,
}
#[allow(clippy::result_unit_err)]
pub trait VulkanLayerProbe {
    fn loader_supported(&self) -> bool;
    fn registrations(&self, target_bits: u16) -> Result<Vec<(String, u32)>, ()>;
    fn inspect_file(&self, path: &str) -> Result<VulkanLayerProbeFile, ()>;
    fn disable_present(&self) -> bool;
}
pub fn probe_vulkan_layer_status(p: &dyn VulkanLayerProbe, root: &str, bits: u16) -> Status {
    if !p.loader_supported() {
        return Status::Unsupported;
    }
    let Ok(records) = p.registrations(bits) else {
        return Status::Invalid;
    };
    let path = format!(r"{}\flat_stream.json", root.trim_end_matches('\\'));
    let mut managed = records
        .iter()
        .filter(|(s, _)| s.eq_ignore_ascii_case(&path));
    let Some((manifest, value)) = managed.next() else {
        return Status::Missing;
    };
    if managed.next().is_some() || !matches!(bits, 32 | 64) {
        return Status::Invalid;
    }
    let inspect = |name: &str| {
        p.inspect_file(name).ok().filter(|f| {
            f.regular
                && !f.reparse
                && f.identity_matches
                && name.eq_ignore_ascii_case(&f.canonical_path)
        })
    };
    let Some(dll) = inspect(manifest).and_then(|f| vulkan_layer_library_path(&f.bytes).ok()) else {
        return Status::Invalid;
    };
    if !dll.eq_ignore_ascii_case(&format!(
        r"{}\VkLayerFlatStreamCapture.dll",
        root.trim_end_matches('\\')
    )) || inspect(&dll).and_then(|f| f.machine_bits) != Some(bits)
    {
        return Status::Invalid;
    }
    if *value != 0 || p.disable_present() {
        Status::Disabled
    } else {
        Status::Ready
    }
}
#[cfg(not(windows))]
pub(super) fn native_status() -> Status {
    Status::Unsupported
}

#[cfg(windows)]
pub(super) fn native_status() -> Status {
    use std::{
        sync::{Mutex, OnceLock},
        time::{Duration, Instant},
    };
    static CACHE: OnceLock<Mutex<Option<(Instant, Status)>>> = OnceLock::new();
    let mut cache = CACHE
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some((timestamp, status)) = cache.as_ref() {
        if timestamp.elapsed() < Duration::from_secs(5) {
            return status.clone();
        }
    }
    let status = probe_native_status();
    *cache = Some((Instant::now(), status.clone()));
    status
}

#[cfg(windows)]
fn probe_native_status() -> Status {
    use std::{
        fs::File,
        io::{Read, Seek, SeekFrom},
        os::windows::fs::{MetadataExt, OpenOptionsExt},
        path::Path,
    };
    struct Registry {
        path: String,
        values: Vec<u32>,
    }
    impl VulkanLayerProbe for Registry {
        fn loader_supported(&self) -> bool {
            true
        }
        fn registrations(&self, _: u16) -> Result<Vec<(String, u32)>, ()> {
            Ok(self
                .values
                .iter()
                .map(|&v| (self.path.clone(), v))
                .collect())
        }
        fn disable_present(&self) -> bool {
            std::env::var_os("FLAT_STREAM_VK_CAPTURE_DISABLE").is_some()
        }
        fn inspect_file(&self, path: &str) -> Result<VulkanLayerProbeFile, ()> {
            let p = Path::new(path);
            for part in p.ancestors() {
                if part.symlink_metadata().map_err(|_| ())?.file_attributes() & 0x400 != 0 {
                    return Err(());
                }
            }
            // Deny concurrent write/delete through inspection. Only inspect the opened file.
            let mut file = File::options()
                .read(true)
                .share_mode(1)
                .custom_flags(0x00200000)
                .open(p)
                .map_err(|_| ())?;
            let meta = file.metadata().map_err(|_| ())?;
            let canonical = p.canonicalize().map_err(|_| ())?;
            let canonical_path = canonical
                .to_str()
                .ok_or(())?
                .trim_start_matches(r"\\?\")
                .to_string();
            let mut bytes = Vec::new();
            let machine_bits = if path.to_ascii_lowercase().ends_with(".dll") {
                let mut dos = [0; 64];
                file.read_exact(&mut dos).map_err(|_| ())?;
                if &dos[..2] != b"MZ" {
                    return Err(());
                }
                file.seek(SeekFrom::Start(
                    u32::from_le_bytes(dos[60..].try_into().map_err(|_| ())?) as u64,
                ))
                .map_err(|_| ())?;
                let mut pe = [0; 24];
                file.read_exact(&mut pe).map_err(|_| ())?;
                if &pe[..4] != b"PE\0\0" || pe[23] & 0x20 == 0 {
                    return Err(());
                }
                Some(match u16::from_le_bytes([pe[4], pe[5]]) {
                    0x8664 => 64,
                    0x14c => 32,
                    _ => return Err(()),
                })
            } else {
                file.take(8193).read_to_end(&mut bytes).map_err(|_| ())?;
                None
            };
            Ok(VulkanLayerProbeFile {
                bytes,
                identity_matches: p.canonicalize().map_err(|_| ())? == canonical,
                canonical_path,
                regular: meta.is_file(),
                reparse: meta.file_attributes() & 0x400 != 0,
                machine_bits,
            })
        }
    }
    let Ok(exe) = std::env::current_exe() else {
        return Status::Invalid;
    };
    let Some(dir) = exe.parent() else {
        return Status::Invalid;
    };
    let Some(root) = dir.to_str() else {
        return Status::Invalid;
    };
    let root = root.trim_start_matches(r"\\?\");
    let path = format!(r"{root}\flat_stream.json");
    let bits = usize::BITS as u16;
    match flat_capture::devices::game_layer_registration(Path::new(&path), bits) {
        Ok(Some(values)) => probe_vulkan_layer_status(&Registry { path, values }, root, bits),
        Ok(None) => Status::Unsupported,
        Err(_) => Status::Invalid,
    }
}
