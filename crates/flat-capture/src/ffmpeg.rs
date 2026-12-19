use crate::{CaptureError, VideoSource};
use flat_render::Frame;
use std::io::Read;
use std::process::{Child, ChildStdout, Command, Stdio};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FfmpegCaptureKind {
    MediaFile {
        path: String,
        looping: bool,
    },
    Monitor {
        display: String,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    },
    Window {
        display: String,
        id: u32,
    },
    X11Grab {
        display: String,
        offset_x: i32,
        offset_y: i32,
    },
    V4l2 {
        device: String,
    },
    Lavfi {
        filter: String,
    },
}

pub struct FfmpegCaptureSource {
    name: String,
    width: u32,
    height: u32,
    fps: u32,
    kind: FfmpegCaptureKind,
    child: Child,
    stdout: Option<ChildStdout>,
    frame_index: u64,
}

pub fn build_ffmpeg_args(
    kind: &FfmpegCaptureKind,
    width: u32,
    height: u32,
    fps: u32,
) -> Vec<String> {
    capture_args(kind, width, height, fps, false)
}

fn capture_args(
    kind: &FfmpegCaptureKind,
    width: u32,
    height: u32,
    fps: u32,
    native_size: bool,
) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
        "-nostdin".to_string(),
    ];
    match kind {
        FfmpegCaptureKind::MediaFile { path, looping } => {
            if *looping {
                args.extend(["-stream_loop".into(), "-1".into()]);
            }
            args.extend([
                "-protocol_whitelist".into(),
                "file".into(),
                "-re".into(),
                "-i".into(),
                path.clone(),
            ]);
        }
        FfmpegCaptureKind::Monitor {
            display,
            x,
            y,
            width,
            height,
        } => {
            args.extend([
                "-f".into(),
                "x11grab".into(),
                "-framerate".into(),
                fps.to_string(),
                "-video_size".into(),
                format!("{width}x{height}"),
                "-i".into(),
                format!("{display}+{x},{y}"),
            ]);
        }
        FfmpegCaptureKind::Window { display, id } => {
            args.extend([
                "-f".into(),
                "x11grab".into(),
                "-framerate".into(),
                fps.to_string(),
                "-window_id".into(),
                id.to_string(),
                "-i".into(),
                display.clone(),
            ]);
        }
        FfmpegCaptureKind::X11Grab {
            display,
            offset_x,
            offset_y,
        } => {
            let input = if *offset_x != 0 || *offset_y != 0 {
                format!("{display}+{offset_x},{offset_y}")
            } else {
                display.clone()
            };
            args.extend([
                "-f".to_string(),
                "x11grab".to_string(),
                "-framerate".to_string(),
                fps.to_string(),
            ]);
            if !native_size {
                args.extend(["-video_size".to_string(), format!("{width}x{height}")]);
            }
            args.extend(["-i".to_string(), input]);
        }
        FfmpegCaptureKind::V4l2 { device } => {
            args.extend(["-f".to_string(), "v4l2".to_string()]);
            if !native_size {
                args.extend([
                    "-framerate".to_string(),
                    fps.to_string(),
                    "-video_size".to_string(),
                    format!("{width}x{height}"),
                ]);
            }
            args.extend(["-i".to_string(), device.clone()]);
        }
        FfmpegCaptureKind::Lavfi { filter } => {
            args.extend([
                "-f".to_string(),
                "lavfi".to_string(),
                "-i".to_string(),
                filter.clone(),
            ]);
        }
    }
    let scale = if native_size && matches!(kind, FfmpegCaptureKind::V4l2 { .. }) {
        format!("fps={fps},scale={width}:{height}")
    } else {
        format!("scale={width}:{height}")
    };
    args.extend([
        "-an".to_string(),
        "-vf".to_string(),
        scale,
        "-f".to_string(),
        "rawvideo".to_string(),
        "-pix_fmt".to_string(),
        "rgba".to_string(),
        "pipe:1".to_string(),
    ]);
    args
}

impl FfmpegCaptureSource {
    pub fn new(
        ffmpeg_bin: &str,
        kind: FfmpegCaptureKind,
        width: u32,
        height: u32,
        fps: u32,
    ) -> Result<Self, CaptureError> {
        Self::spawn(ffmpeg_bin, kind, width, height, fps, false)
    }

    /// Captures the full display or the camera's native input format, then scales the output.
    pub fn native_input(
        ffmpeg_bin: &str,
        kind: FfmpegCaptureKind,
        width: u32,
        height: u32,
        fps: u32,
    ) -> Result<Self, CaptureError> {
        Self::spawn(ffmpeg_bin, kind, width, height, fps, true)
    }

    fn spawn(
        ffmpeg_bin: &str,
        kind: FfmpegCaptureKind,
        width: u32,
        height: u32,
        fps: u32,
        native_size: bool,
    ) -> Result<Self, CaptureError> {
        if width == 0 || height == 0 || fps == 0 {
            return Err(CaptureError::InvalidConfig(format!(
                "invalid capture dimensions {width}x{height}@{fps}"
            )));
        }
        if matches!(&kind, FfmpegCaptureKind::MediaFile { path, .. } if path.trim().is_empty() || path.starts_with('-'))
        {
            return Err(CaptureError::InvalidConfig("invalid media path".into()));
        }
        let args = capture_args(&kind, width, height, fps, native_size);
        let mut command = Command::new(ffmpeg_bin);
        command
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = command.spawn().map_err(|source| {
            if source.kind() == std::io::ErrorKind::NotFound {
                CaptureError::FfmpegNotFound(ffmpeg_bin.to_string())
            } else {
                CaptureError::Spawn {
                    bin: ffmpeg_bin.to_string(),
                    source,
                }
            }
        })?;
        let stdout = child.stdout.take().ok_or_else(|| CaptureError::Spawn {
            bin: ffmpeg_bin.to_string(),
            source: std::io::Error::other("ffmpeg stdout pipe was not created"),
        })?;
        Ok(Self {
            name: format!("ffmpeg-{}", capture_kind_name(&kind)),
            width,
            height,
            fps,
            kind,
            child,
            stdout: Some(stdout),
            frame_index: 0,
        })
    }

    pub fn kind(&self) -> &FfmpegCaptureKind {
        &self.kind
    }

    pub fn fps(&self) -> u32 {
        self.fps
    }

    pub fn frame_index(&self) -> u64 {
        self.frame_index
    }

    pub fn try_wait(&mut self) -> Result<Option<std::process::ExitStatus>, CaptureError> {
        self.child
            .try_wait()
            .map_err(|e| CaptureError::FrameRead(e.to_string()))
    }

    /// Moves pipe reads to a worker while this source retains ownership of the child process.
    pub fn take_reader(&mut self) -> Option<impl FnMut() -> Result<Frame, CaptureError> + Send> {
        let mut stdout = self.stdout.take()?;
        let (width, height) = self.dimensions();
        Some(move || read_frame(&mut stdout, width, height))
    }
}

fn capture_kind_name(kind: &FfmpegCaptureKind) -> &'static str {
    match kind {
        FfmpegCaptureKind::MediaFile { .. } => "media",
        FfmpegCaptureKind::Monitor { .. } => "monitor",
        FfmpegCaptureKind::Window { .. } => "window",
        FfmpegCaptureKind::X11Grab { .. } => "x11grab",
        FfmpegCaptureKind::V4l2 { .. } => "v4l2",
        FfmpegCaptureKind::Lavfi { .. } => "lavfi",
    }
}

impl VideoSource for FfmpegCaptureSource {
    fn name(&self) -> &str {
        &self.name
    }

    fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn capture_frame(&mut self) -> Result<Frame, CaptureError> {
        let stdout = self.stdout.as_mut().ok_or_else(|| {
            CaptureError::Unavailable("ffmpeg frame reader was moved to a worker".into())
        })?;
        let frame = read_frame(stdout, self.width, self.height).map_err(|err| {
            CaptureError::FrameRead(format!(
                "ffmpeg {} frame {} read failed: {err}",
                capture_kind_name(&self.kind),
                self.frame_index
            ))
        })?;
        self.frame_index = self.frame_index.wrapping_add(1);
        Ok(frame)
    }
}

fn read_frame(reader: &mut ChildStdout, width: u32, height: u32) -> Result<Frame, CaptureError> {
    let mut data = vec![0; width as usize * height as usize * 4];
    reader
        .read_exact(&mut data)
        .map_err(|err| CaptureError::FrameRead(err.to_string()))?;
    Frame::from_rgba(width, height, data).map_err(|err| CaptureError::FrameRead(err.to_string()))
}

impl Drop for FfmpegCaptureSource {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn media_file_args_and_validation() {
    for looping in [true, false] {
        let args = build_ffmpeg_args(
            &FfmpegCaptureKind::MediaFile {
                path: "a b.mp4".into(),
                looping,
            },
            640,
            360,
            30,
        );
        assert_eq!(
            args.windows(2).any(|pair| pair == ["-stream_loop", "-1"]),
            looping
        );
        assert!(args.windows(3).any(|v| v == ["-re", "-i", "a b.mp4"]));
        assert!(args
            .join(" ")
            .contains("scale=640:360 -f rawvideo -pix_fmt rgba pipe:1"));
    }
    for path in ["", " ", "-flag"] {
        assert!(matches!(
            FfmpegCaptureSource::new(
                "unused",
                FfmpegCaptureKind::MediaFile {
                    path: path.into(),
                    looping: false
                },
                1,
                1,
                1
            ),
            Err(CaptureError::InvalidConfig(_))
        ));
    }
}
