pub mod browser_host;
#[cfg(windows)]
mod game_windows;
pub mod texture_share;
pub mod native;
pub mod native_linux;
pub mod native_macos;
pub mod native_win;
pub use native::*;
pub mod devices;
pub use devices::{list_video_targets, parse_ffmpeg_dshow_video_devices, VideoCaptureTarget, VideoTargetKind};
pub mod ffmpeg;
pub mod sources;

pub use ffmpeg::{build_ffmpeg_args, FfmpegCaptureKind, FfmpegCaptureSource};
pub use flat_render::Frame;
pub use sources::{CameraMockSource, ColorBarsSource, ScreenMockSource};

use thiserror::Error;

#[derive(Debug, Error)]
pub enum CaptureError {
    #[error("ffmpeg binary not found: {0}")]
    FfmpegNotFound(String),
    #[error("failed to spawn ffmpeg `{bin}`: {source}")]
    Spawn {
        bin: String,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to read frame from capture source: {0}")]
    FrameRead(String),
    #[error("capture configuration is invalid: {0}")]
    InvalidConfig(String),
    #[error("capture source is unavailable: {0}")]
    Unavailable(String),
}

pub trait VideoSource {
    fn name(&self) -> &str;
    fn dimensions(&self) -> (u32, u32);
    fn is_available(&self) -> bool {
        true
    }
    fn capture_frame(&mut self) -> Result<Frame, CaptureError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_bars_virtual_source_advances() {
        let mut source = ColorBarsSource::new(160, 90);
        assert_eq!(source.name(), "color-bars");
        assert_eq!(source.dimensions(), (160, 90));
        assert!(source.is_available());
        let f1 = source.capture_frame().unwrap();
        let f2 = source.capture_frame().unwrap();
        assert_eq!((f1.width, f1.height), (160, 90));
        assert_eq!(f1.data.len(), 160 * 90 * 4);
        assert_ne!(f1.data, f2.data);
        // Color bars cover multiple distinct colors.
        let mut colors = std::collections::HashSet::new();
        for x in (0..160).step_by(20) {
            colors.insert(f1.pixel(x, 20).unwrap());
        }
        assert!(colors.len() >= 4);
    }

    #[test]
    fn camera_and_screen_mocks_render() {
        let mut camera = CameraMockSource::new(128, 96);
        let cam_frame = camera.capture_frame().unwrap();
        assert_eq!((cam_frame.width, cam_frame.height), (128, 96));
        assert!(cam_frame.data.iter().any(|&b| b != 0));
        let cam_frame2 = camera.capture_frame().unwrap();
        for frame in [cam_frame, cam_frame2] {
            assert_eq!(frame.data.len(), 128 * 96 * 4);
            for pixel in frame.data.chunks_exact(4) {
                assert_eq!(pixel, [18, 20, 26, 255]);
            }
        }

        let mut screen = ScreenMockSource::new(200, 120);
        let scr_frame = screen.capture_frame().unwrap();
        assert_eq!((scr_frame.width, scr_frame.height), (200, 120));
        let scr_frame2 = screen.capture_frame().unwrap();
        assert_ne!(scr_frame, scr_frame2);
    }

    #[test]
    fn ffmpeg_args_include_expected_input_formats() {
        let x11 = build_ffmpeg_args(
            &FfmpegCaptureKind::X11Grab {
                display: ":99".to_string(),
                offset_x: 10,
                offset_y: 20,
            },
            640,
            360,
            30,
        );
        let joined = x11.join(" ");
        assert!(joined.contains("x11grab"));
        assert!(joined.contains(":99+10,20"));
        assert!(joined.contains("640x360"));
        assert!(joined.contains("rawvideo"));
        assert!(joined.contains("rgba"));

        let v4l2 = build_ffmpeg_args(
            &FfmpegCaptureKind::V4l2 {
                device: "/dev/video0".to_string(),
            },
            320,
            240,
            15,
        );
        let joined = v4l2.join(" ");
        assert!(joined.contains("v4l2"));
        assert!(joined.contains("/dev/video0"));
        assert!(joined.contains("320x240"));

        let lavfi = build_ffmpeg_args(
            &FfmpegCaptureKind::Lavfi {
                filter: "testsrc2=size=64x48:rate=10".to_string(),
            },
            64,
            48,
            10,
        );
        let joined = lavfi.join(" ");
        assert!(joined.contains("lavfi"));
        assert!(joined.contains("testsrc2=size=64x48:rate=10"));
    }

    #[test]
    fn missing_ffmpeg_returns_safe_error() {
        let result = FfmpegCaptureSource::new(
            "definitely-missing-ffmpeg-binary",
            FfmpegCaptureKind::Lavfi {
                filter: "testsrc2=size=64x48:rate=10".to_string(),
            },
            64,
            48,
            10,
        );
        assert!(matches!(result, Err(CaptureError::FfmpegNotFound(_))));
    }

    #[test]
    fn invalid_dimensions_rejected() {
        let result = FfmpegCaptureSource::new(
            "ffmpeg",
            FfmpegCaptureKind::Lavfi {
                filter: "testsrc2".to_string(),
            },
            0,
            48,
            10,
        );
        assert!(matches!(result, Err(CaptureError::InvalidConfig(_))));
    }

    #[test]
    fn lavfi_input_is_scaled_to_requested_dimensions() {
        let mut source = match FfmpegCaptureSource::new(
            "ffmpeg",
            FfmpegCaptureKind::Lavfi {
                filter: "testsrc=size=64x64:rate=1:duration=1".into(),
            },
            128,
            128,
            1,
        ) {
            Ok(source) => source,
            Err(CaptureError::FfmpegNotFound(_)) => return,
            Err(err) => panic!("unexpected ffmpeg spawn error: {err}"),
        };
        let frame = source.capture_frame().unwrap();
        assert_eq!((frame.width, frame.height), (128, 128));
        assert_eq!(frame.data.len(), 128 * 128 * 4);
        assert!(frame.data.chunks_exact(4).all(|pixel| pixel[3] == 255));
        assert!(source.capture_frame().is_err());
    }

    #[test]
    fn real_ffmpeg_lavfi_capture_reads_frames() {
        let source_result = FfmpegCaptureSource::new(
            "ffmpeg",
            FfmpegCaptureKind::Lavfi {
                filter: "testsrc2=size=64x48:rate=10".to_string(),
            },
            64,
            48,
            10,
        );
        let mut source = match source_result {
            Ok(source) => source,
            Err(CaptureError::FfmpegNotFound(_)) => return,
            Err(err) => panic!("unexpected ffmpeg spawn error: {err}"),
        };
        assert_eq!(source.dimensions(), (64, 48));
        let frame = source.capture_frame().unwrap();
        assert_eq!((frame.width, frame.height), (64, 48));
        assert_eq!(frame.data.len(), 64 * 48 * 4);
        assert!(frame.data.iter().any(|&b| b != 0));
        let frame2 = source.capture_frame().unwrap();
        assert_ne!(frame.data, frame2.data);
    }
}
