// The extension reopens "frame" after each atomic rename. Existing mappings
// remain valid snapshots even while the producer publishes the next frame.
use super::{protocol, VirtualCameraConfig};
#[cfg(any(target_os = "macos", all(test, any(unix, windows))))]
use super::{validate_virtual_camera_device_for, VirtualCameraBackend};
use crate::{ffmpeg::validate_frame, OutputError};
use flat_render::Frame;
#[cfg(any(target_os = "macos", all(test, any(unix, windows))))]
use std::path::Path;
use std::{fs, io::Write, path::PathBuf};

#[cfg(target_os = "macos")]
const SETUP_HINT: &str =
    "macOS の仮想カメラには CoreMediaIO カメラ機能拡張が必要です。このリリースには同梱されていません。";

#[cfg(any(target_os = "macos", test))]
fn registered(list: &str) -> bool {
    list.lines().any(|line| {
        line.split_whitespace()
            .any(|v| v == "com.flatstream.studio.camera")
            && line.trim_end().ends_with("[activated enabled]")
    })
}

#[cfg(target_os = "macos")]
pub(super) fn detect() -> super::VirtualCameraCapability {
    let active = std::process::Command::new("/usr/bin/systemextensionsctl")
        .arg("list")
        .output()
        .is_ok_and(|o| o.status.success() && registered(&String::from_utf8_lossy(&o.stdout)));
    let devices = active
        .then(super::default_virtual_camera_device)
        .into_iter()
        .collect();
    super::capability(active, devices, (!active).then_some(SETUP_HINT))
}

fn io(source: std::io::Error) -> OutputError {
    OutputError::Io {
        stream: "CoreMediaIO bridge",
        source,
    }
}

#[cfg(any(target_os = "macos", all(test, unix)))]
fn lock_bridge(path: &Path) -> Result<BridgeLock, OutputError> {
    use rustix::fs::{flock, open, FlockOperation, Mode, OFlags};

    let lock = open(
        path,
        OFlags::CREATE | OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::RUSR | Mode::WUSR,
    )
    .map_err(|e| io(e.into()))?;
    match flock(&lock, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(BridgeLock { _file: lock.into() }),
        Err(rustix::io::Errno::WOULDBLOCK) => Err(OutputError::InvalidConfig(
            "CoreMediaIO bridge is already in use".into(),
        )),
        Err(e) => Err(io(e.into())),
    }
}

#[cfg(all(test, windows))]
fn lock_bridge(path: &Path) -> Result<BridgeLock, OutputError> {
    use std::os::windows::fs::OpenOptionsExt;

    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(path)
        .map(|file| BridgeLock { _file: file })
        .map_err(io)
}

struct BridgeLock {
    _file: fs::File,
}

#[cfg(any(target_os = "macos", all(test, unix)))]
impl Drop for BridgeLock {
    fn drop(&mut self) {
        // A concurrent fork may still hold a copy of the descriptor until exec.
        let _ = rustix::fs::flock(&self._file, rustix::fs::FlockOperation::Unlock);
    }
}

struct Bridge {
    directory: PathBuf,
    _lock: BridgeLock,
}

pub struct VirtualCameraOutput {
    config: VirtualCameraConfig,
    bridge: Option<Bridge>,
    sequence: u64,
}
impl VirtualCameraOutput {
    pub fn start(config: VirtualCameraConfig) -> Result<Self, OutputError> {
        #[cfg(target_os = "macos")]
        {
            validate_virtual_camera_device_for(
                &config.device,
                VirtualCameraBackend::MacOsCoreMediaIo,
            )?;
            if !detect().available {
                return Err(OutputError::InvalidConfig(SETUP_HINT.into()));
            }
            Self::open(config, &std::env::temp_dir())
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = config;
            Err(OutputError::InvalidConfig(
                "CoreMediaIO requires macOS".into(),
            ))
        }
    }

    #[cfg(any(target_os = "macos", all(test, any(unix, windows))))]
    fn open(config: VirtualCameraConfig, root: &Path) -> Result<Self, OutputError> {
        validate_virtual_camera_device_for(&config.device, VirtualCameraBackend::MacOsCoreMediaIo)?;
        protocol::payload_len(config.width, config.height, config.fps)?;
        let dir = root.join(format!("flat-stream-vcam-{}", config.device));
        // Keep the lock file beside the bridge and leave it in place, so every
        // producer locks the same file even while replacing a stale directory.
        let lock = lock_bridge(&dir.with_extension("lock"))?;
        match fs::remove_dir_all(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io(e)),
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(&dir).map_err(io)?;
        }
        #[cfg(not(unix))]
        fs::create_dir(&dir).map_err(io)?;
        Ok(Self {
            config,
            bridge: Some(Bridge {
                directory: dir,
                _lock: lock,
            }),
            sequence: 0,
        })
    }
    pub fn device(&self) -> &str {
        &self.config.device
    }
    pub fn is_live(&mut self) -> bool {
        self.bridge.is_some()
    }
    pub fn write_frame(&mut self, frame: &Frame) -> Result<(), OutputError> {
        let bridge = self.bridge.as_ref().ok_or(OutputError::AlreadyFinished)?;
        let dir = &bridge.directory;
        validate_frame(frame, self.config.width, self.config.height)?;
        let packet = protocol::encode(
            frame,
            self.config.fps,
            self.sequence,
            protocol::PixelFormat::Bgra,
        )?;
        let mut next = tempfile::NamedTempFile::new_in(dir).map_err(io)?;
        next.write_all(&packet).map_err(io)?;
        next.persist(dir.join("frame")).map_err(|e| io(e.error))?;
        self.sequence = self.sequence.wrapping_add(1);
        Ok(())
    }
    pub fn stop(&mut self) -> Result<(), OutputError> {
        if let Some(bridge) = &self.bridge {
            let dir = &bridge.directory;
            if let Err(e) = fs::remove_file(dir.join("frame")) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    return Err(io(e));
                }
            }
            fs::remove_dir(dir).map_err(io)?;
            self.bridge = None;
        }
        Ok(())
    }
}
impl Drop for VirtualCameraOutput {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn extension_status() {
        assert!(registered(
            "* * ID com.flatstream.studio.camera (1) Camera [activated enabled]"
        ));
        assert!(!registered(
            "com.flatstream.studio.camera [activated disabled]"
        ));
        assert!(!registered("other.camera [activated enabled]"));
    }
    #[cfg(any(unix, windows))]
    #[test]
    fn atomic_snapshots_and_cleanup() {
        let root = tempfile::tempdir().unwrap();
        let cfg = VirtualCameraConfig {
            device: "Test".into(),
            width: 2,
            height: 2,
            fps: 30,
        };
        let path = root.path().join("flat-stream-vcam-Test");
        for explicit in [true, false] {
            let mut camera = VirtualCameraOutput::open(cfg.clone(), root.path()).unwrap();
            assert!(VirtualCameraOutput::open(cfg.clone(), root.path()).is_err());
            for i in 0..2 {
                camera
                    .write_frame(&Frame::filled(2, 2, [i, 1, 2, 3]))
                    .unwrap();
                let data = fs::read(path.join("frame")).unwrap();
                let packet = protocol::decode(&data).unwrap();
                assert_eq!(packet.sequence, i as u64);
                assert_eq!(packet.payload, [2, 1, i, 3].repeat(4));
            }
            if explicit {
                camera.stop().unwrap();
                assert!(!camera.is_live());
                assert!(!path.exists());
            }
            drop(camera);
            assert!(!path.exists());
        }
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn recovers_stale_bridge_but_rejects_live_owner() {
        let root = tempfile::tempdir().unwrap();
        let config = VirtualCameraConfig {
            device: "Stale".into(),
            width: 2,
            height: 2,
            fps: 30,
        };
        let path = root.path().join("flat-stream-vcam-Stale");
        for lockfile_exists in [false, true] {
            fs::create_dir(&path).unwrap();
            fs::write(path.join("abandoned"), b"incomplete frame").unwrap();
            if lockfile_exists {
                assert!(path.with_extension("lock").exists());
            }
            let mut camera = VirtualCameraOutput::open(config.clone(), root.path()).unwrap();
            assert!(!path.join("abandoned").exists());
            assert!(VirtualCameraOutput::open(config.clone(), root.path()).is_err());
            camera
                .write_frame(&Frame::filled(2, 2, [1, 2, 3, 4]))
                .unwrap();
            assert!(path.join("frame").exists());
        }
    }
}
