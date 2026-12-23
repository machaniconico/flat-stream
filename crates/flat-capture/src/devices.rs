use crate::FfmpegCaptureKind;
use flat_core::probe::probe;
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, fs};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoTargetKind {
    Screen,
    Window,
    Camera,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoCaptureTarget {
    pub id: String,
    pub name: String,
    pub kind: VideoTargetKind,
    pub source_spec: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

fn target(
    kind: VideoTargetKind,
    spec: String,
    name: &str,
    size: Option<(u32, u32)>,
) -> VideoCaptureTarget {
    VideoCaptureTarget {
        id: spec.clone(),
        name: name.into(),
        kind,
        source_spec: spec,
        width: size.map(|s| s.0),
        height: size.map(|s| s.1),
    }
}

fn dimension(value: &str) -> Option<u32> {
    value.parse().ok().filter(|v| (1..=65535).contains(v))
}

fn geometry(value: &str) -> Option<(u32, u32, i32, i32)> {
    let pixels = |s: &str| {
        if let Some((px, mm)) = s.split_once('/') {
            mm.parse::<u32>().ok()?;
            dimension(px)
        } else {
            dimension(s)
        }
    };
    let (w, rest) = value.split_once('x')?;
    let (h, offsets) = rest.split_at(rest.find(['+', '-'])?);
    let (x, y) = offsets.split_at(1 + offsets[1..].find(['+', '-'])?);
    Some((pixels(w)?, pixels(h)?, x.parse().ok()?, y.parse().ok()?))
}

// Monitor coordinates are relative to the current local DISPLAY.
pub fn monitor_input(spec: &str, display: &str) -> Option<FfmpegCaptureKind> {
    let (width, height, x, y) = geometry(spec.strip_prefix("x11grab:")?)?;
    Some(FfmpegCaptureKind::Monitor {
        display: display.into(),
        width,
        height,
        x,
        y,
    })
}

pub fn parse_xrandr(output: &str) -> Vec<VideoCaptureTarget> {
    output
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            fields.next()?.strip_suffix(':')?.parse::<u32>().ok()?;
            let name = fields.next()?.trim_start_matches(['+', '*']);
            if name.is_empty() {
                return None;
            }
            let (w, h, x, y) = geometry(fields.next()?)?;
            Some(target(
                VideoTargetKind::Screen,
                format!("x11grab:{w}x{h}{x:+}{y:+}"),
                name,
                Some((w, h)),
            ))
        })
        .collect()
}

pub fn window_id(value: &str) -> Option<u32> {
    u32::from_str_radix(value.strip_prefix("0x")?, 16)
        .ok()
        .filter(|id| *id != 0)
}

pub fn parse_wmctrl(output: &str) -> Vec<VideoCaptureTarget> {
    output
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let id = fields.next()?;
            window_id(id)?;
            for _ in 0..3 {
                fields.next()?.parse::<i32>().ok()?;
            }
            let size = (dimension(fields.next()?)?, dimension(fields.next()?)?);
            fields.next()?; // host
            let title = fields.collect::<Vec<_>>().join(" ");
            Some(target(
                VideoTargetKind::Window,
                format!("window:{id}"),
                if title.is_empty() { id } else { &title },
                Some(size),
            ))
        })
        .collect()
}

pub fn parse_camera(path: &str, name: Option<&str>) -> Option<VideoCaptureTarget> {
    let index = path.strip_prefix("/dev/video")?;
    if index.is_empty() || !index.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let label = name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(path);
    Some(target(
        VideoTargetKind::Camera,
        format!("v4l2:{path}"),
        label,
        None,
    ))
}

pub fn list_video_targets() -> Vec<VideoCaptureTarget> {
    list_video_targets_excluding(None)
}

pub fn list_video_targets_excluding(exclude: Option<String>) -> Vec<VideoCaptureTarget> {
    use VideoTargetKind::*;
    let mut targets = vec![
        target(Screen, "screen-0".into(), "既定の画面", None),
        target(Camera, "camera-0".into(), "既定のカメラ", None),
        target(Screen, "color-bars".into(), "カラーバー", None),
    ];
    if cfg!(target_os = "linux") && !cfg!(test) {
        if let Some(output) = probe("xrandr", &["--listmonitors"], false) {
            targets.extend(parse_xrandr(&output));
        }
        if let Some(output) = probe("wmctrl", &["-lG"], false) {
            targets.extend(parse_wmctrl(&output));
        }
        if let Ok(entries) = fs::read_dir("/dev") {
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(path) = path.to_str().filter(|p| p.starts_with("/dev/video")) else {
                    continue;
                };
                let name = std::path::Path::new("/sys/class/video4linux")
                    .join(entry.file_name())
                    .join("name");
                let label = fs::read_to_string(name).ok();
                if let Some(camera) = parse_camera(path, label.as_deref()) {
                    targets.push(camera);
                }
            }
        }
    }
    if !cfg!(test) {
        if let Some(backend) = crate::texture_share::platform_texture_share_backend() {
            targets.extend(crate::texture_share::discover(backend, exclude));
        }
    }
    let mut seen = HashSet::new();
    targets.retain(|t| seen.insert(t.id.clone()));
    targets
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn monitors_keep_pixel_dimensions_and_signed_offsets() {
        let screens = parse_xrandr("Monitors: 2\n 0: +*eDP-1 1920/310x1080/170+0+0 eDP-1\n 1: +HDMI 800x600-800+12 HDMI\n2: bad 0x8+0+0\n3: bad 9x9+0\n4: bad 1/x2x3+0+0");
        assert_eq!(screens.len(), 2);
        assert_eq!(screens[0].name, "eDP-1");
        assert_eq!(screens[0].source_spec, "x11grab:1920x1080+0+0");
        assert_eq!(screens[1].height, Some(600));
        assert!(matches!(
            monitor_input(&screens[1].source_spec, ":1"),
            Some(FfmpegCaptureKind::Monitor {
                x: -800,
                y: 12,
                width: 800,
                ..
            })
        ));
    }
    #[test]
    fn windows_preserve_titles_and_reject_invalid_rows() {
        let windows = parse_wmctrl("0x01ab -1 -80 42 640 480 host 日本語 Title\n0x02 0 0 0 1 1 host\n0xff 1 2\n0xZZ 0 1 2 3 4 h t\n0x0 1 1 1 1 1 h t\n0x34 0 0 0 0 5 h t");
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].source_spec, "window:0x01ab");
        assert_eq!(windows[0].name, "日本語 Title");
        assert_eq!(windows[0].width, Some(640));
        assert_eq!(windows[1].name, "0x02");
    }
    #[test]
    fn cameras_require_numbered_device_paths() {
        let c = parse_camera("/dev/video12", Some(" USB Cam\n")).unwrap();
        assert_eq!(c.name, "USB Cam");
        assert_eq!(c.source_spec, "v4l2:/dev/video12");
        assert_eq!(c.width, None);
        for name in [None, Some(" ")] {
            assert_eq!(
                parse_camera("/dev/video0", name).unwrap().name,
                "/dev/video0"
            );
        }
        for path in [
            "/dev/video",
            "/dev/video-1",
            "/dev/video1/../video0",
            "video1",
            "/dev/video+2",
        ] {
            assert!(parse_camera(path, None).is_none());
        }
        assert_eq!(list_video_targets().len(), 3);
    }
}
