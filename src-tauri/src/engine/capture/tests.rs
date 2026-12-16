use super::*;
use crate::engine::StudioEngine;
use flat_core::{BusRouting, Easing, Layer, LayerKind, MagicMoveTransition, Project, Slide, Transform};

#[test]
fn chooses_default_and_explicit_devices_but_leaves_virtual_ids_alone() {
    let devices = CaptureDevices {
        linux: true,
        display: Some(":17".into()),
        default_camera: true,
        pulse: true,
        ffmpeg: None,
    };
    assert!(matches!(
        devices.video_device(VideoKind::Screen, "screen-0"),
        Some(FfmpegCaptureKind::X11Grab { display, .. }) if display == ":17"
    ));
    assert!(matches!(
        devices.video_device(VideoKind::Camera, "camera-0"),
        Some(FfmpegCaptureKind::V4l2 { device }) if device == "/dev/video0"
    ));
    assert!(devices
        .video_device(VideoKind::Window, "screen-0")
        .is_none());
    for id in [
        "virtual",
        "mock-camera",
        "camera-mock",
        "screen-mock",
        "Color_Bars",
    ] {
        assert!(devices.video_device(VideoKind::Screen, id).is_none());
        assert!(devices.video_device(VideoKind::Camera, id).is_none());
    }

    let mut source = AudioSourceConfig::new("mic", "Mic");
    source.kind = AudioSourceKind::Microphone;
    assert_eq!(
        devices.audio_device(&source),
        Some(("pulse", "default".into()))
    );
    source.kind = AudioSourceKind::SystemAudio;
    assert_eq!(
        devices.audio_device(&source),
        Some(("pulse", "@DEFAULT_MONITOR@".into()))
    );
    source.id = "virtual:system".into();
    assert_eq!(devices.audio_device(&source), None);

    let headless = CaptureDevices {
        linux: true,
        ..CaptureDevices::default()
    };
    assert!(headless
        .video_device(VideoKind::Screen, "screen-0")
        .is_none());
    assert!(headless
        .video_device(VideoKind::Camera, "camera-0")
        .is_none());
    assert!(matches!(
        headless.video_device(VideoKind::Camera, "v4l2:/dev/video7"),
        Some(FfmpegCaptureKind::V4l2 { device }) if device == "/dev/video7"
    ));
    source.id = "pulse:desk.monitor".into();
    assert_eq!(
        headless.audio_device(&source),
        Some(("pulse", "desk.monitor".into()))
    );
}

#[test]
fn rejects_video_devices_outside_the_allowlist() {
    let devices = CaptureDevices {
        linux: true,
        display: Some(":17".into()),
        default_camera: true,
        ..CaptureDevices::default()
    };
    for id in ["x11grab::0", "x11grab::0.0", "x11grab::1", ":17.3"] {
        assert!(matches!(
            devices.video_device(VideoKind::Screen, id),
            Some(FfmpegCaptureKind::X11Grab { .. })
        ));
    }
    for (kind, id) in [
        (VideoKind::Screen, "x11grab:evil.host:0"),
        (VideoKind::Screen, "x11grab::0.0+10,10"),
        (VideoKind::Screen, ":0."),
        (VideoKind::Screen, "x11grab::"),
        (VideoKind::Camera, "v4l2:/etc/passwd"),
        (VideoKind::Camera, "/dev/null"),
        (VideoKind::Camera, "v4l2:/dev/video"),
        (VideoKind::Camera, "v4l2:/dev/video1/../video0"),
    ] {
        assert!(devices.video_device(kind, id).is_none(), "{id}");
    }
}

#[test]
fn missing_capture_binary_falls_back_to_mock_frames_and_silence() {
    let devices = CaptureDevices {
        linux: true,
        ffmpeg: Some("flat-stream-test-nonexistent-ffmpeg".into()),
        ..CaptureDevices::default()
    };
    for (kind, id, dimensions) in [
        (VideoKind::Screen, "x11grab::17", (320, 180)),
        (VideoKind::Camera, "v4l2:/dev/video7", (160, 120)),
    ] {
        let mut input = VideoInput::new(&devices, kind, id);
        let frame = input.frame().unwrap();
        assert_eq!((frame.width, frame.height), dimensions);
        assert_eq!(input.mode(), CaptureMode::Fallback);
    }
    let mut mic = AudioSourceConfig::new("pulse:mic", "Mic");
    mic.kind = AudioSourceKind::Microphone;
    let mut input = AudioInput::new(&devices, &mic, 48_000, 2);
    assert_eq!(input.samples(&devices, 480).unwrap(), vec![0.0; 960]);
    assert_eq!(input.mode(), CaptureMode::Fallback);
}

#[cfg(unix)]
#[test]
fn keeps_screen_capture_and_last_frame_across_slide_switches_and_visibility_changes() {
    use std::{fs, os::unix::fs::PermissionsExt};

    let dir = tempfile::tempdir().unwrap();
    let ffmpeg = dir.path().join("ffmpeg");
    let calls = dir.path().join("ffmpeg.calls");
    fs::write(
        &ffmpeg,
        r#"#!/bin/sh
printf 'started\n' >> "$0.calls"
cat "$0.screen"
exec sleep 60
"#,
    )
    .unwrap();
    fs::set_permissions(&ffmpeg, fs::Permissions::from_mode(0o700)).unwrap();
    let screen = [253, 16, 60, 255];
    fs::write(dir.path().join("ffmpeg.screen"), screen.repeat(1280 * 720)).unwrap();

    let engine = StudioEngine::with_capture_devices(CaptureDevices {
        linux: true,
        display: Some(":42".into()),
        ffmpeg: Some(ffmpeg.to_str().unwrap().into()),
        ..CaptureDevices::default()
    });
    let mut project = Project::default();
    let mut screen_layer = Layer::new(
        "screen",
        "Screen",
        LayerKind::Screen {
            source_id: "screen-0".into(),
        },
    )
    .with_transform(Transform::new(
        0.0,
        0.0,
        project.canvas_width as f32,
        project.canvas_height as f32,
    ));
    let cut = MagicMoveTransition::new(0, Easing::Linear);
    project.slides = vec![
        Slide::new("a", "A")
            .with_layers(vec![screen_layer.clone()])
            .with_transition(cut),
        Slide::new("b", "B").with_transition(cut),
    ];
    engine.replace_project(project).unwrap();

    let render_pixel = || lock(&engine.scene).render((64, 36)).unwrap().0.pixel(16, 18);
    let screen_mode = || {
        engine
            .get_output_stats()
            .capture
            .screen
            .get("screen-0")
            .copied()
    };
    render_pixel();
    let deadline = Instant::now() + Duration::from_secs(2);
    while screen_mode() != Some(CaptureMode::Live) {
        assert!(Instant::now() < deadline, "screen capture did not start");
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(render_pixel(), Some(screen));

    engine.select_slide("b").unwrap();
    assert_ne!(render_pixel(), Some(screen));
    assert_eq!(screen_mode(), Some(CaptureMode::Live));
    engine.select_slide("a").unwrap();
    assert_eq!(render_pixel(), Some(screen));

    screen_layer.transform.visible = false;
    engine.update_layer("a", screen_layer.clone()).unwrap();
    assert_ne!(render_pixel(), Some(screen));
    assert_eq!(screen_mode(), Some(CaptureMode::Live));
    screen_layer.transform.visible = true;
    engine.update_layer("a", screen_layer).unwrap();
    assert_eq!(render_pixel(), Some(screen));
    assert_eq!(fs::read_to_string(calls).unwrap(), "started\n");

    engine.delete_layer("a", "screen").unwrap();
    assert_ne!(render_pixel(), Some(screen));
    assert_eq!(screen_mode(), None);
}

#[test]
fn stalled_feed_expires_before_the_first_packet_and_after_a_live_packet() {
    for latest in [None, Some(Instant::now() - CAPTURE_TIMEOUT)] {
        let mut input = CaptureInput {
            live: Some(LiveCapture {
                _process: (),
                feed: Arc::new(Mutex::new(Feed {
                    buffer: Some(7),
                    latest,
                    closed: false,
                })),
                started: Instant::now() - CAPTURE_TIMEOUT,
            }),
            fallback: (),
            fallback_mode: CaptureMode::Fallback,
        };
        assert_eq!(input.mode(), CaptureMode::Fallback);
        assert_eq!(input.live_data(Option::take), None);
        assert!(input.live.is_none());
    }
}

#[cfg(unix)]
#[test]
fn engine_consumes_device_frames_and_pcm_then_falls_back_on_eof() {
    use flat_audio::AudioBus;
    use std::{fs, os::unix::fs::PermissionsExt};

    let dir = tempfile::tempdir().unwrap();
    let ffmpeg = dir.path().join("ffmpeg");
    let calls = dir.path().join("ffmpeg.calls");
    fs::write(
        &ffmpeg,
        r#"#!/bin/sh
printf '%s\n' "$*" >> "$0.calls"
case " $* " in
    *' -f x11grab '*) cat "$0.screen";;
    *' -f v4l2 '*) cat "$0.camera";;
    *' -f pulse '*) cat "$0.audio";;
    *) exit 1;;
esac
while [ ! -e "$0.stop" ]; do sleep 0.01; done
"#,
    )
    .unwrap();
    fs::set_permissions(&ffmpeg, fs::Permissions::from_mode(0o700)).unwrap();

    let screen = [253, 16, 60, 255];
    let camera = [8, 240, 35, 255];
    fs::write(dir.path().join("ffmpeg.screen"), screen.repeat(1280 * 720)).unwrap();
    fs::write(dir.path().join("ffmpeg.camera"), camera.repeat(640 * 480)).unwrap();
    fs::write(
        dir.path().join("ffmpeg.audio"),
        0.25_f32.to_le_bytes().repeat(9_600),
    )
    .unwrap();

    let engine = StudioEngine::with_capture_devices(CaptureDevices {
        linux: true,
        display: Some(":42".into()),
        default_camera: true,
        pulse: true,
        ffmpeg: Some(ffmpeg.to_str().unwrap().into()),
    });
    let mut project = Project::default();
    let mut audio = AudioSourceConfig::new("system", "System Audio");
    audio.kind = AudioSourceKind::SystemAudio;
    audio.buses = BusRouting::all();
    project.audio_sources = vec![audio];
    let ids = "shared-id".to_string();
    let half = project.canvas_width as f32 / 2.0;
    let height = project.canvas_height as f32;
    project.slides = vec![Slide::new("inputs", "Inputs").with_layers(vec![
        Layer::new(
            "screen",
            "Screen",
            LayerKind::Screen {
                source_id: ids.clone(),
            },
        )
        .with_transform(Transform::new(0.0, 0.0, half, height)),
        Layer::new(
            "camera",
            "Camera",
            LayerKind::Camera {
                device_id: ids.clone(),
            },
        )
        .with_transform(Transform::new(half, 0.0, half, height)),
    ])];
    engine.replace_project(project).unwrap();

    let render = || lock(&engine.scene).render((64, 36)).unwrap().0;
    render();
    engine.poll_audio_meters().unwrap();
    let wait_for_mode = |mode| {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let status = engine.get_output_stats().capture;
            if status.screen[&ids] == mode
                && status.camera[&ids] == mode
                && status.audio["system"] == mode
            {
                break;
            }
            assert!(Instant::now() < deadline, "capture did not reach {mode:?}");
            thread::sleep(Duration::from_millis(5));
        }
    };
    wait_for_mode(CaptureMode::Live);
    let frame = render();
    assert_eq!(frame.pixel(16, 18), Some(screen));
    assert_eq!(frame.pixel(48, 18), Some(camera));
    let mixed = lock(&engine.scene).mix(480).unwrap();
    for bus in AudioBus::ALL {
        assert!(mixed.bus(bus).iter().all(|sample| *sample > 0.0));
    }
    let capabilities = engine.get_system_capabilities().capture;
    assert_eq!(capabilities.screen[&ids], CaptureMode::Live);
    assert_eq!(capabilities.camera[&ids], CaptureMode::Live);
    assert_eq!(capabilities.audio["system"], CaptureMode::Live);
    let args = fs::read_to_string(calls).unwrap();
    assert!(args.contains("-f x11grab -framerate 30 -i :42"));
    assert!(args.contains("-f v4l2 -i /dev/video0"));
    assert!(args.contains("-f pulse -i @DEFAULT_MONITOR@"));

    fs::write(dir.path().join("ffmpeg.stop"), []).unwrap();
    wait_for_mode(CaptureMode::Fallback);
    let frame = render();
    assert_ne!(frame.pixel(16, 18), Some(screen));
    assert_ne!(frame.pixel(48, 18), Some(camera));
    let mixed = lock(&engine.scene).mix(480).unwrap();
    for bus in AudioBus::ALL {
        assert!(mixed.bus(bus).iter().all(|sample| *sample == 0.0));
    }
}
