use crate::ffmpeg::{validate_frame, InputWriter};
use flat_render::Frame;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::{
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use super::VirtualCameraConfig;
use crate::{FfmpegConfig, OutputError};
pub fn validate_virtual_camera_device(device: &str) -> Result<(), OutputError> {
    if device
        .strip_prefix("/dev/video")
        .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
    {
        Ok(())
    } else {
        Err(OutputError::InvalidConfig(
            "expected a V4L2 device such as /dev/video10".into(),
        ))
    }
}

pub fn build_virtual_camera_args(cfg: &VirtualCameraConfig) -> Vec<String> {
    let mut args = FfmpegConfig::new(cfg.width, cfg.height, cfg.fps).video_input_args();
    // Avoid frame-thread buffering: startup waits for the first output frame.
    args.extend(
        [
            "-threads:v",
            "1",
            "-f",
            "v4l2",
            "-pix_fmt",
            "yuv420p",
            &cfg.device,
        ]
        .map(String::from),
    );
    args
}

pub struct VirtualCameraOutput {
    config: VirtualCameraConfig,
    child: Child,
    writer: Option<InputWriter>,
}

impl VirtualCameraOutput {
    pub fn start(config: VirtualCameraConfig) -> Result<Self, OutputError> {
        validate_virtual_camera_device(&config.device)?;
        FfmpegConfig::new(config.width, config.height, config.fps).validate()?;
        if !cfg!(target_os = "linux") {
            return Err(OutputError::InvalidConfig(
                "V4L2 virtual cameras require Linux".into(),
            ));
        }
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::FileTypeExt;
            let meta = std::fs::symlink_metadata(&config.device).map_err(|e| {
                OutputError::InvalidConfig(format!("cannot access {}: {e}", config.device))
            })?;
            if !meta.file_type().is_char_device() {
                return Err(OutputError::InvalidConfig(format!(
                    "{} is not a character device",
                    config.device
                )));
            }
        }

        let args = build_virtual_camera_args(&config);
        Self::spawn(config, args)
    }

    fn spawn(config: VirtualCameraConfig, args: Vec<String>) -> Result<Self, OutputError> {
        // FFmpeg opens the device only after receiving video. Wait for its
        // first progress report before exposing a live camera to the studio.
        let child = Command::new("ffmpeg")
            .args(["-stats_period", "0.05", "-progress", "pipe:1"])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|source| OutputError::FfmpegSpawn {
                bin: "ffmpeg".into(),
                source,
            })?;
        let mut camera = Self {
            config,
            child,
            writer: None,
        };
        let stdin = camera.child.stdin.take().expect("piped stdin");
        let stdout = camera.child.stdout.take().expect("piped stdout");
        let io_error = |source| OutputError::Io {
            stream: "virtual camera",
            source,
        };
        camera.writer = Some(InputWriter::spawn("virtual camera", stdin).map_err(io_error)?);
        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .spawn(move || {
                let mut ready = Some(tx);
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    if line
                        .strip_prefix("frame=")
                        .and_then(|v| v.trim().parse::<u64>().ok())
                        .is_some_and(|n| n > 0)
                    {
                        if let Some(tx) = ready.take() {
                            let _ = tx.send(());
                        }
                    }
                }
            })
            .map_err(io_error)?;
        let frame = Frame::new(camera.config.width, camera.config.height);
        camera.write_frame(&frame)?;
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut ready = false;
        while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
            match rx.recv_timeout(remaining.min(Duration::from_millis(150))) {
                Ok(()) => {
                    ready = true;
                    break;
                }
                Err(mpsc::RecvTimeoutError::Timeout) if camera.is_live() => {
                    camera.write_frame(&frame)?;
                }
                Err(_) => break,
            }
        }
        if !ready || !camera.is_live() {
            return Err(OutputError::InvalidConfig(format!(
                "cannot output video to {} (check v4l2loopback and write permissions)",
                camera.device()
            )));
        }
        Ok(camera)
    }

    pub fn device(&self) -> &str {
        &self.config.device
    }

    pub fn is_live(&mut self) -> bool {
        self.writer.is_some() && matches!(self.child.try_wait(), Ok(None))
    }

    pub fn write_frame(&mut self, frame: &Frame) -> Result<(), OutputError> {
        validate_frame(frame, self.config.width, self.config.height)?;
        if !self.is_live() {
            return Err(OutputError::InvalidConfig(format!(
                "virtual camera {} stopped",
                self.device()
            )));
        }
        let writer = self.writer.as_ref().ok_or(OutputError::AlreadyFinished)?;
        if !writer.backlogged(frame.data.len(), frame.data.len() * 2) {
            writer.send(frame.data.clone())?;
        }
        Ok(())
    }

    pub fn stop(&mut self) -> Result<(), OutputError> {
        let _ = self.child.kill();
        self.child.wait().map_err(|source| OutputError::Io {
            stream: "virtual camera wait",
            source,
        })?;
        if let Some(mut writer) = self.writer.take() {
            writer.close();
            // Killing a live sink may interrupt a pending frame.
            let _ = writer.join();
        }
        Ok(())
    }
}

impl Drop for VirtualCameraOutput {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

#[cfg(target_os = "linux")]
pub(super) fn detect() -> super::VirtualCameraCapability {
    use std::os::unix::fs::FileTypeExt;
    let mut devices: Vec<_> = std::fs::read_dir("/dev")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|t| t.is_char_device()))
        .filter_map(|entry| entry.path().into_os_string().into_string().ok())
        .filter(|path| validate_virtual_camera_device(path).is_ok())
        .collect();
    devices.sort();
    // A physical capture device alone is not evidence of a loopback sink.
    let default = super::default_virtual_camera_device();
    let available = devices.contains(&default)
        && std::path::Path::new("/sys/module/v4l2loopback").exists()
        && Command::new("ffmpeg")
            .arg("-version")
            .output()
            .is_ok_and(|o| o.status.success());
    super::capability(
        available,
        devices,
        (!available).then_some(
            "FFmpeg と v4l2loopback を用意し、/dev/video10 の書き込み権限を確認してください。",
        ),
    )
}
#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn raw_video_handshake_and_shutdown() {
        let cfg = VirtualCameraConfig {
            device: "/dev/null".into(),
            width: 160,
            height: 90,
            fps: 30,
        };
        let mut args = build_virtual_camera_args(&cfg);
        // Exercise the real encoder and pipes without requiring v4l2loopback.
        let muxer = args.iter_mut().find(|arg| *arg == "v4l2").unwrap();
        *muxer = "rawvideo".into();
        let mut camera = VirtualCameraOutput::spawn(cfg, args).unwrap();
        assert!(camera.is_live());
        assert!(matches!(
            camera.write_frame(&Frame::new(2, 2)),
            Err(OutputError::FrameSizeMismatch { .. })
        ));
        camera.write_frame(&Frame::new(160, 90)).unwrap();
        camera.stop().unwrap();
        assert!(!camera.is_live());
        assert!(camera.write_frame(&Frame::new(160, 90)).is_err());
    }

    #[test]
    fn device_allowlist_and_missing_device() {
        for name in ["/dev/video0", "/dev/video123"] {
            validate_virtual_camera_device(name).unwrap();
        }
        for name in [
            "",
            "/dev/video",
            "/dev/video-1",
            "/dev/video0;exit",
            "/dev/video0/../null",
            "/dev/video1\n",
            "-i",
            "/dev/video１",
        ] {
            assert!(validate_virtual_camera_device(name).is_err());
        }
        let cfg = VirtualCameraConfig {
            device: "/dev/video999999999".into(),
            width: 640,
            height: 480,
            fps: 30,
        };
        assert!(build_virtual_camera_args(&cfg).join(" ").ends_with("-f rawvideo -pix_fmt rgba -s 640x480 -r 30 -i pipe:0 -threads:v 1 -f v4l2 -pix_fmt yuv420p /dev/video999999999"));
        assert!(matches!(
            VirtualCameraOutput::start(cfg),
            Err(OutputError::InvalidConfig(_))
        ));
    }
}
