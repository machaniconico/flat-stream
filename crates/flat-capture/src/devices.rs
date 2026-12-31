use crate::FfmpegCaptureKind;
use flat_core::probe::{
    dshow_devices, probe, probe_with_timeout, DshowKind, DSHOW_ARGS, DSHOW_TIMEOUT,
};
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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ambiguous: bool,
    #[serde(skip)]
    pub alternative_name: Option<String>,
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
        ambiguous: false,
        alternative_name: None,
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

#[cfg(any(windows, test))]
const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
#[cfg(any(windows, test))]
const WS_EX_APPWINDOW: u32 = 0x0004_0000;

#[cfg(any(windows, test))]
struct WinWindowCandidate<'a> {
    hwnd: u64,
    pid: u32,
    title: &'a str,
    visible: bool,
    cloaked: bool,
    has_visible_owner: bool,
    ex_style: u32,
    minimized: bool,
    size: Option<(i64, i64)>,
}

#[cfg(any(windows, test))]
fn build_windows_window_target(
    window: WinWindowCandidate<'_>,
    own_pid: u32,
) -> Option<VideoCaptureTarget> {
    let hwnd_u32 = u32::try_from(window.hwnd).ok()?;
    let title = window.title.trim();
    let is_app_window = window.ex_style & WS_EX_APPWINDOW != 0;
    let tool_only = window.ex_style & WS_EX_TOOLWINDOW != 0 && !is_app_window;
    if hwnd_u32 == 0
        || !window.visible
        || window.cloaked
        || (window.has_visible_owner && !is_app_window)
        || tool_only
        || window.pid == own_pid
        || title.is_empty()
    {
        return None;
    }
    let size = window.size.and_then(|(w, h)| {
        if window.minimized || w <= 0 || h <= 0 {
            return None;
        }
        Some((u32::try_from(w).ok()?, u32::try_from(h).ok()?))
    });
    Some(target(
        VideoTargetKind::Window,
        format!("wgc:window:{hwnd_u32:#x}"),
        title,
        size,
    ))
}

#[cfg(windows)]
use win32::enumerate_windows;

#[cfg(windows)]
mod win32 {
    use super::{build_windows_window_target, VideoCaptureTarget, WinWindowCandidate};
    use std::{
        ffi::c_void,
        mem::size_of,
        panic::{catch_unwind, AssertUnwindSafe},
    };

    const GWL_EXSTYLE: i32 = -20;
    const GW_OWNER: u32 = 4;
    const DWMWA_CLOAKED: u32 = 14;

    #[derive(Default)]
    #[repr(C)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[link(name = "user32")]
    extern "system" {
        fn EnumWindows(callback: extern "system" fn(isize, isize) -> i32, data: isize) -> i32;
        fn GetShellWindow() -> isize;
        fn IsWindowVisible(hwnd: isize) -> i32;
        fn IsIconic(hwnd: isize) -> i32;
        fn InternalGetWindowText(hwnd: isize, text: *mut u16, capacity: i32) -> i32;
        fn GetWindowRect(hwnd: isize, rect: *mut Rect) -> i32;
        // The Win32 headers map GetWindowLongPtrW to GetWindowLongW on 32-bit Windows.
        #[cfg_attr(target_pointer_width = "32", link_name = "GetWindowLongW")]
        fn GetWindowLongPtrW(hwnd: isize, index: i32) -> isize;
        fn GetWindow(hwnd: isize, command: u32) -> isize;
        fn GetWindowThreadProcessId(hwnd: isize, pid: *mut u32) -> u32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcessId() -> u32;
    }

    #[link(name = "dwmapi")]
    extern "system" {
        fn DwmGetWindowAttribute(hwnd: isize, attribute: u32, value: *mut c_void, size: u32)
            -> i32;
    }

    struct WindowEnumeration {
        own_pid: u32,
        shell_hwnd: isize,
        targets: Vec<VideoCaptureTarget>,
    }

    pub(super) fn enumerate_windows() -> Vec<VideoCaptureTarget> {
        // SAFETY: GetCurrentProcessId takes no arguments.
        let own_pid = unsafe { GetCurrentProcessId() };
        // SAFETY: GetShellWindow takes no arguments.
        let shell_hwnd = unsafe { GetShellWindow() };
        let mut state = WindowEnumeration {
            own_pid,
            shell_hwnd,
            targets: Vec::new(),
        };
        // SAFETY: EnumWindows invokes the callback synchronously with the supplied data.
        // The state stays alive and is accessed only by the callback until enumeration returns.
        unsafe {
            EnumWindows(
                collect_window,
                (&mut state as *mut WindowEnumeration) as isize,
            )
        };
        state.targets
    }

    extern "system" fn collect_window(hwnd: isize, data: isize) -> i32 {
        catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: enumerate_windows supplies an exclusive pointer that remains valid
            // for the duration of this synchronous callback.
            let state = unsafe { &mut *(data as *mut WindowEnumeration) };
            if state.shell_hwnd != 0 && hwnd == state.shell_hwnd {
                return 1;
            }
            if let Some(target) = read_window(hwnd, state.own_pid) {
                state.targets.push(target);
            }
            1
        }))
        .unwrap_or(0)
    }

    pub(super) fn window_pid(hwnd: isize) -> Option<u32> {
        let mut pid = 0;
        // SAFETY: The output pointer is writable for one DWORD.
        let thread = unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        (thread != 0 && pid != 0).then_some(pid)
    }

    fn read_window(hwnd: isize, own_pid: u32) -> Option<VideoCaptureTarget> {
        let pid = window_pid(hwnd)?;
        let mut cloaked = 0u32;
        let mut title = [0u16; 1024];
        let mut rect = Rect::default();
        // SAFETY: hwnd comes from EnumWindows. Each output pointer is writable for
        // the requested size, and Rect has the Win32 RECT layout.
        let window = unsafe {
            if DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                (&mut cloaked as *mut u32).cast(),
                size_of::<u32>() as u32,
            ) < 0
            {
                return None;
            }
            // This reads the caption without sending WM_GETTEXT to the window.
            let len = InternalGetWindowText(hwnd, title.as_mut_ptr(), title.len() as i32);
            let minimized = IsIconic(hwnd) != 0;
            let size = (!minimized && GetWindowRect(hwnd, &mut rect) != 0).then(|| {
                (
                    i64::from(rect.right) - i64::from(rect.left),
                    i64::from(rect.bottom) - i64::from(rect.top),
                )
            });
            let title = String::from_utf16_lossy(&title[..(len.max(0) as usize).min(title.len())]);
            let owner = GetWindow(hwnd, GW_OWNER);
            let has_visible_owner = owner != 0 && IsWindowVisible(owner) != 0;
            build_windows_window_target(
                WinWindowCandidate {
                    hwnd: hwnd as usize as u64,
                    pid,
                    title: &title,
                    visible: IsWindowVisible(hwnd) != 0,
                    cloaked: cloaked != 0,
                    has_visible_owner,
                    ex_style: GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32,
                    minimized,
                    size,
                },
                own_pid,
            )?
        };
        // The window may have closed or its handle may have been reused during the queries.
        (window_pid(hwnd) == Some(pid)).then_some(window)
    }
}

pub fn parse_ffmpeg_dshow_video_devices(stderr: &str) -> Vec<VideoCaptureTarget> {
    dshow_devices(stderr, DshowKind::Video)
        .into_iter()
        .map(|device| {
            let mut camera = target(
                VideoTargetKind::Camera,
                format!("dshow:video={}", device.selector),
                device.name,
                None,
            );
            camera.ambiguous = device.ambiguous;
            camera.alternative_name = device.alternative_name;
            camera
        })
        .collect()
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
    #[cfg(windows)]
    if cfg!(target_os = "windows") && !cfg!(test) {
        targets.extend(enumerate_windows());
    }
    if cfg!(windows) && !cfg!(test) {
        if let Some(output) = probe_with_timeout("ffmpeg", DSHOW_ARGS, true, DSHOW_TIMEOUT) {
            targets.extend(parse_ffmpeg_dshow_video_devices(&output));
        }
    }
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

    const OWN_PID: u32 = 100;

    fn windows_candidate() -> WinWindowCandidate<'static> {
        WinWindowCandidate {
            hwnd: 0x1ab,
            pid: 200,
            title: "  日本語のウィンドウ\t",
            visible: true,
            cloaked: false,
            has_visible_owner: false,
            ex_style: 0,
            minimized: false,
            size: Some((640, 480)),
        }
    }

    #[test]
    fn windows_targets_preserve_trimmed_titles_and_round_trip_native_specs() {
        use crate::NativeCaptureTarget;

        for (hwnd, spec) in [
            (1, "wgc:window:0x1"),
            (0x1ab, "wgc:window:0x1ab"),
            (u64::from(u32::MAX), "wgc:window:0xffffffff"),
        ] {
            let window = WinWindowCandidate {
                hwnd,
                ..windows_candidate()
            };
            let target = build_windows_window_target(window, OWN_PID).unwrap();
            assert_eq!(target.kind, VideoTargetKind::Window);
            assert_eq!(target.name, "日本語のウィンドウ");
            assert_eq!(target.id, spec);
            assert_eq!(target.source_spec, spec);
            assert_eq!((target.width, target.height), (Some(640), Some(480)));
            let parsed = NativeCaptureTarget::parse(&target.source_spec).unwrap();
            assert_eq!(parsed, NativeCaptureTarget::WgcWindow { hwnd });
            assert_eq!(parsed.to_spec(), target.source_spec);
        }
    }

    #[test]
    fn windows_targets_exclude_ineligible_windows() {
        type ModifyCandidate = fn(&mut WinWindowCandidate<'static>);
        let cases: [(&str, ModifyCandidate); 9] = [
            ("invisible", |w| w.visible = false),
            ("cloaked", |w| w.cloaked = true),
            ("visible owner", |w| w.has_visible_owner = true),
            ("tool window", |w| w.ex_style = WS_EX_TOOLWINDOW),
            ("own process", |w| w.pid = OWN_PID),
            ("empty title", |w| w.title = ""),
            ("whitespace title", |w| w.title = " \t\u{3000}\n"),
            ("zero handle", |w| w.hwnd = 0),
            ("oversized handle", |w| w.hwnd = u64::from(u32::MAX) + 1),
        ];
        for (label, modify) in cases {
            let mut window = windows_candidate();
            modify(&mut window);
            assert!(
                build_windows_window_target(window, OWN_PID).is_none(),
                "{label}"
            );
        }
    }

    #[test]
    fn windows_targets_include_windows_with_hidden_owners() {
        let window = WinWindowCandidate {
            hwnd: 0x5e0f78,
            title: "AmaRecTV 3.10",
            has_visible_owner: false,
            ..windows_candidate()
        };
        let target = build_windows_window_target(window, OWN_PID).unwrap();
        assert_eq!(target.name, "AmaRecTV 3.10");
        assert_eq!(target.source_spec, "wgc:window:0x5e0f78");
    }

    #[test]
    fn windows_targets_include_windows_with_visible_owners_and_appwindow_style() {
        let window = WinWindowCandidate {
            has_visible_owner: true,
            ex_style: WS_EX_APPWINDOW,
            ..windows_candidate()
        };
        assert!(build_windows_window_target(window, OWN_PID).is_some());
    }

    #[test]
    fn windows_targets_include_tool_windows_with_appwindow_style() {
        let window = WinWindowCandidate {
            ex_style: WS_EX_TOOLWINDOW | WS_EX_APPWINDOW,
            ..windows_candidate()
        };
        assert!(build_windows_window_target(window, OWN_PID).is_some());
    }

    #[test]
    fn windows_targets_keep_minimized_or_unsized_windows_without_dimensions() {
        for (minimized, size) in [
            (true, Some((640, 480))),
            (true, None),
            (false, None),
            (false, Some((0, 480))),
            (false, Some((640, 0))),
            (false, Some((-1, 480))),
            (false, Some((640, -1))),
        ] {
            let window = WinWindowCandidate {
                minimized,
                size,
                ..windows_candidate()
            };
            let target = build_windows_window_target(window, OWN_PID).unwrap();
            assert_eq!((target.width, target.height), (None, None));
        }
    }

    #[test]
    fn target_listing_is_deterministic_during_tests() {
        let targets = list_video_targets();
        let specs: Vec<_> = targets.iter().map(|t| t.source_spec.as_str()).collect();
        assert_eq!(specs, ["screen-0", "camera-0", "color-bars"]);
        assert_eq!(
            list_video_targets_excluding(Some("screen-0".into())),
            targets
        );
    }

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

#[cfg(windows)]
pub use crate::game_windows::{game_layer_registration, GameWindowOwner};

#[cfg(windows)]
pub(crate) fn game_window_pid(hwnd: u64) -> Option<u32> {
    win32::window_pid(hwnd as isize)
}
