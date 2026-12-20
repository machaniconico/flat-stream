use crate::OutputError;
use serde::{Deserialize, Serialize};
#[derive(Debug, Clone)]
pub struct VirtualCameraConfig {
    pub device: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

pub mod linux;
pub mod macos;
pub mod protocol;
pub mod windows;

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
use linux as platform;
pub use linux::{build_virtual_camera_args, validate_virtual_camera_device};
#[cfg(target_os = "macos")]
use macos as platform;
pub use platform::VirtualCameraOutput;
#[cfg(target_os = "windows")]
use windows as platform;

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum VirtualCameraBackend {
    V4l2,
    WindowsSharedMemory,
    MacOsCoreMediaIo,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VirtualCameraCapability {
    pub backend: VirtualCameraBackend,
    pub available: bool,
    pub default_device: String,
    pub detected_devices: Vec<String>,
    pub setup_hint: Option<String>,
}

fn backend() -> VirtualCameraBackend {
    if cfg!(target_os = "windows") {
        VirtualCameraBackend::WindowsSharedMemory
    } else if cfg!(target_os = "macos") {
        VirtualCameraBackend::MacOsCoreMediaIo
    } else {
        VirtualCameraBackend::V4l2
    }
}

pub fn default_virtual_camera_device() -> String {
    match backend() {
        VirtualCameraBackend::V4l2 => "/dev/video10",
        VirtualCameraBackend::WindowsSharedMemory => windows::UNITY,
        VirtualCameraBackend::MacOsCoreMediaIo => "Flat Stream Virtual Camera",
    }
    .into()
}

fn capability(
    available: bool,
    detected_devices: Vec<String>,
    setup_hint: Option<&str>,
) -> VirtualCameraCapability {
    VirtualCameraCapability {
        backend: backend(),
        available,
        default_device: default_virtual_camera_device(),
        detected_devices,
        setup_hint: setup_hint.map(str::to_owned),
    }
}

pub fn detect_virtual_camera_capability() -> VirtualCameraCapability {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    {
        platform::detect()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        capability(false, vec![], Some("Unsupported platform"))
    }
}

pub fn validate_virtual_camera_device_for(
    device: &str,
    backend: VirtualCameraBackend,
) -> Result<(), OutputError> {
    if backend == VirtualCameraBackend::V4l2 {
        return validate_virtual_camera_device(device);
    }
    if device.len() <= 64
        && device.trim() == device
        && device.bytes().any(|c| c.is_ascii_alphanumeric())
        && device
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b' ' | b'-' | b'_'))
    {
        Ok(())
    } else {
        Err(OutputError::InvalidConfig("expected a camera name of up to 64 ASCII letters, digits, spaces, hyphens or underscores".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn capability_matches_platform() {
        let c = detect_virtual_camera_capability();
        assert_eq!(c.default_device, default_virtual_camera_device());
        validate_virtual_camera_device_for(&c.default_device, c.backend).unwrap();
        for d in c.detected_devices {
            validate_virtual_camera_device_for(&d, c.backend).unwrap();
        }
        if !c.available {
            assert!(!c.setup_hint.unwrap().is_empty());
        }
    }
    #[test]
    fn device_names() {
        use VirtualCameraBackend::*;
        for b in [WindowsSharedMemory, MacOsCoreMediaIo] {
            for s in [
                "Flat Stream Virtual Camera",
                "Unity Video Capture",
                "Cam_0-A",
                &"A".repeat(64),
            ] {
                validate_virtual_camera_device_for(s, b).unwrap();
            }
            for s in [
                "",
                "   ",
                "../cam",
                "a\\b",
                "cam\n",
                "a\0b",
                "/dev/video0",
                "a;b",
                &"A".repeat(65),
            ] {
                assert!(validate_virtual_camera_device_for(s, b).is_err());
            }
        }
        assert!(validate_virtual_camera_device_for("/dev/video0", V4l2).is_ok());
        assert!(validate_virtual_camera_device_for("Cam", V4l2).is_err());
    }
}
