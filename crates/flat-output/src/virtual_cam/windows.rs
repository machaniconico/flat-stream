#[cfg(not(target_os = "windows"))]
use super::VirtualCameraConfig;
#[cfg(not(target_os = "windows"))]
use crate::OutputError;
#[cfg(target_os = "windows")]
use std::process::Command;

pub(super) const UNITY: &str = "Unity Video Capture";

#[cfg(target_os = "windows")]
mod native;
#[cfg(target_os = "windows")]
pub use native::VirtualCameraOutput;
#[cfg(not(target_os = "windows"))]
pub struct VirtualCameraOutput;
#[cfg(not(target_os = "windows"))]
impl VirtualCameraOutput {
    pub fn start(_: VirtualCameraConfig) -> Result<Self, OutputError> {
        Err(OutputError::InvalidConfig(
            "DirectShow shared memory requires Windows".into(),
        ))
    }
}

#[cfg(target_os = "windows")]
fn ffmpeg_dshow_command() -> Command {
    use std::os::windows::process::CommandExt;

    let mut cmd = Command::new("ffmpeg");
    cmd.creation_flags(0x0800_0000).args([
        "-hide_banner",
        "-list_devices",
        "true",
        "-f",
        "dshow",
        "-i",
        "dummy",
    ]);
    cmd
}

#[cfg(target_os = "windows")]
pub(super) fn detect() -> super::VirtualCameraCapability {
    let found = ffmpeg_dshow_command().output().is_ok_and(|o| {
        String::from_utf8_lossy(&o.stderr)
            .lines()
            .any(|line| line.contains("\"Unity Video Capture\" (video)"))
    });
    let devices = found
        .then(super::default_virtual_camera_device)
        .into_iter()
        .collect();
    super::capability(
        true,
        devices,
        (!found).then_some(
            "Unity Video Capture を自動検出できませんでした。アプリに表示されない場合は、UnityCapture の DirectShow フィルターを確認してください。",
        ),
    )
}

#[cfg(any(target_os = "windows", test))]
fn ring_mapping_name(device: &str) -> String {
    // Keep the existing mapping names for spaces. Valid device names cannot
    // contain '%', so a literal underscore has its own unambiguous encoding.
    let suffix = device.replace('_', "%5F").replace(' ', "_");
    format!(r"Local\FlatStreamVirtualCam_{suffix}")
}

#[cfg(test)]
#[test]
fn mapping_names_distinguish_spaces_from_underscores() {
    assert_ne!(ring_mapping_name("A B"), ring_mapping_name("A_B"));
    assert_eq!(
        ring_mapping_name(UNITY),
        r"Local\FlatStreamVirtualCam_Unity_Video_Capture"
    );
}

#[cfg(all(test, not(target_os = "windows")))]
#[test]
fn direct_start_requires_windows() {
    let cfg = VirtualCameraConfig {
        device: UNITY.into(),
        width: 2,
        height: 2,
        fps: 30,
    };
    assert!(
        matches!(VirtualCameraOutput::start(cfg),Err(OutputError::InvalidConfig(msg)) if msg.contains("Windows"))
    );
}
