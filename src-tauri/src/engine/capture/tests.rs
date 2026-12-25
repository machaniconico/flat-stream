use super::*;
use crate::engine::StudioEngine;
#[cfg(unix)]
use flat_core::{BusRouting, Transform};
use flat_core::{Easing, Layer, LayerKind, MagicMoveTransition, Project, Slide};

#[test]
fn chooses_default_and_explicit_devices_but_leaves_virtual_ids_alone() {
    let devices = CaptureDevices {
        linux: true,
        display: Some(":17".into()),
        default_camera: true,
        pulse: true,
        windows: false,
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

    let render_pixel = || {
        lock(&engine.scene)
            .render((64, 36))
            .unwrap()
            .0
            .pixel(16, 18)
    };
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
                _process: Box::new(()),
                feed: Arc::new(Mutex::new(Feed {
                    buffer: Some(7),
                    latest,
                    closed: false,
                })),
                started: Instant::now() - CAPTURE_TIMEOUT,
                startup_timeout: CAPTURE_TIMEOUT,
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
        windows: false,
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

#[test]
fn explicit_audio_routes_override_ids_and_respect_platforms() {
    let linux = CaptureDevices {
        linux: true,
        ..Default::default()
    };
    let windows = CaptureDevices {
        windows: true,
        ..Default::default()
    };
    let mut source = AudioSourceConfig::new("pulse:old", "Player");
    source.kind = AudioSourceKind::Application;
    for (spec, driver, device) in [
        ("pulse:desk.monitor", "pulse", "desk.monitor"),
        ("pulse:sink-input:17", "pulse", "@DEFAULT_MONITOR@"),
        ("pipewire:52", "pulse", "@DEFAULT_MONITOR@"),
        ("alsa:hw:0,1", "alsa", "hw:0,1"),
    ] {
        source.device_spec = Some(spec.into());
        assert_eq!(linux.audio_device(&source), Some((driver, device.into())));
        assert_eq!(windows.audio_device(&source), None);
    }
    source.device_spec = Some("dshow:audio=マイク (USB)".into());
    assert_eq!(
        windows.audio_device(&source),
        Some(("dshow", "audio=マイク (USB)".into()))
    );
    assert_eq!(linux.audio_device(&source), None);
    source.kind = AudioSourceKind::Microphone;
    source.device_spec = Some("pipewire:42".into());
    assert_eq!(
        linux.audio_device_with(&source, |id| {
            assert_eq!(id, 42);
            Some("alsa_input.usb".into())
        }),
        Some(("pulse", "alsa_input.usb".into()))
    );
    assert_eq!(linux.audio_device_with(&source, |_| None), None);
    source.device_spec = None;
    assert_eq!(linux.audio_device(&source), Some(("pulse", "old".into())));
    source.id = "dshow:audio=Stereo Mix".into();
    assert_eq!(
        windows.audio_device(&source),
        Some(("dshow", "audio=Stereo Mix".into()))
    );
}

#[test]
fn invalid_routes_never_fall_through_to_a_default_or_id() {
    let devices = CaptureDevices {
        linux: true,
        windows: true,
        pulse: true,
        ..Default::default()
    };
    let mut source = AudioSourceConfig::new("pulse:valid", "Mic");
    source.kind = AudioSourceKind::Microphone;
    for spec in [
        "",
        "-i",
        "pulse:",
        "pulse:-evil",
        "pulse: -evil",
        "pulse:bad\nname",
        "pulse:sink-input:",
        "pulse:sink-input:+1",
        "pulse:sink-input:2:3",
        "alsa:-f",
        "alsa:hw\0",
        "pipewire:",
        "pipewire:４",
        "pipewire:2.2",
        "pipewire:4294967296",
        "dshow:video=camera",
        "dshow:audio=",
        "dshow:audio=-evil",
        "dshow:audio=mic:video=camera",
        "dshow:audio=mic\r",
        "lavfi:sine",
        "unknown",
    ] {
        source.device_spec = Some(spec.into());
        assert_eq!(devices.audio_device(&source), None, "{spec:?}");
    }
    source.device_spec = None;
    for id in ["-i", "pulse:-evil", "bad\tinput", "alsa:-f"] {
        source.id = id.into();
        assert_eq!(devices.audio_device(&source), None);
    }
}

#[test]
fn changing_only_the_application_device_replaces_the_input_and_falls_back_to_silence() {
    let engine = StudioEngine::with_capture_devices(CaptureDevices {
        linux: true,
        ffmpeg: Some("flat-stream-nonexistent-ffmpeg".into()),
        ..Default::default()
    });
    engine.replace_project(Project::default()).unwrap();
    let mut source = AudioSourceConfig::new("app", "Player");
    source.kind = AudioSourceKind::Application;
    engine.add_audio_source(source.clone()).unwrap();
    assert_eq!(
        lock(&engine.scene).audio_sources["app"].mode(),
        CaptureMode::Virtual
    );
    source.device_spec = Some("pulse:sink-input:24".into());
    engine.update_audio_source(source).unwrap();
    let mut scene = lock(&engine.scene);
    assert_eq!(
        scene.audio_sources["app"].device,
        Some(("pulse", "@DEFAULT_MONITOR@".into()))
    );
    let mixed = scene.mix(480).unwrap();
    assert_eq!(scene.audio_sources["app"].mode(), CaptureMode::Fallback);
    assert!(mixed
        .bus(flat_audio::AudioBus::Stream)
        .iter()
        .all(|&s| s == 0.0));
}

#[test]
fn legacy_project_audio_round_trips_without_device_spec_and_new_specs_are_sanitized() {
    let mut project =
        Project::from_json(r#"{"audio_sources":[{"id":"mic","name":"Mic","kind":"microphone"}]}"#)
            .unwrap();
    let mut expected = AudioSourceConfig::new("mic", "Mic");
    expected.kind = AudioSourceKind::Microphone;
    assert_eq!(project.audio_sources, [expected]);
    assert!(!project.to_json().unwrap().contains("device_spec"));
    project.audio_sources[0].device_spec = Some("  pulse:マイ\0ク\n  ".into());
    let cleaned = Project::from_json(&project.to_json().unwrap()).unwrap();
    assert_eq!(
        cleaned.audio_sources[0].device_spec.as_deref(),
        Some("pulse:マイク")
    );
    project.audio_sources[0].device_spec = Some(" \r\t ".into());
    project.sanitize();
    assert_eq!(project.audio_sources[0].device_spec, None);
}

#[test]
fn enumerated_regions_and_window_ids_use_local_display() {
    let devices = CaptureDevices {
        linux: true,
        display: Some(":0".into()),
        ..CaptureDevices::default()
    };
    assert!(matches!(
        devices.video_device(VideoKind::Screen, "x11grab:1920x1080+1200+0"),
        Some(FfmpegCaptureKind::Monitor { x: 1200, width: 1920, .. })
    ));
    assert!(matches!(
        devices.video_device(VideoKind::Window, "window:0x12"),
        Some(FfmpegCaptureKind::Window { id: 18, .. })
    ));
    assert!(devices.video_device(VideoKind::Window, "window:0x12;bad").is_none());
}

#[test]
fn paused_or_deleted_media_drops_capture_immediately() {
    let engine = StudioEngine::new();
    let project = engine.get_project();
    let slide = &project.slides[0].id;
    let layer = |playing| Layer::new("clip", "clip", LayerKind::Media {
        path: "missing.mp4".into(),
        looping: true,
        playing,
        muted: false,
        volume: 1.0,
    });
    engine.add_layer(slide, layer(true)).unwrap();
    let render = || {
        let mut scene = lock(&engine.scene);
        scene.render((64, 36)).unwrap();
        assert_eq!(scene.capture_status().media["clip"], CaptureMode::Fallback);
    };
    render();
    engine.update_layer(slide, layer(false)).unwrap();
    assert!(engine.get_output_stats().capture.media.is_empty());
    engine.update_layer(slide, layer(true)).unwrap();
    render();
    engine.delete_layer(slide, "clip").unwrap();
    assert!(engine.get_output_stats().capture.media.is_empty());
}

#[test]
fn outgoing_media_keeps_its_input_until_the_transition_ends() {
    let engine = StudioEngine::new();
    let clip = Layer::new("clip", "clip", LayerKind::Media {
        path: "test.mp4".into(),
        looping: true,
        playing: true,
        muted: false,
        volume: 1.0,
    });
    let project = Project {
        slides: vec![
            Slide::new("a", "A").with_layers(vec![clip]),
            Slide::new("b", "B").with_transition(MagicMoveTransition::new(5000, Easing::Linear)),
        ],
        ..Project::default()
    };
    engine.replace_project(project).unwrap();
    {
        let mut scene = lock(&engine.scene);
        scene.render((64, 36)).unwrap();
        // Mark the fallback so a freshly created input cannot pass this check.
        scene.media_sources.get_mut("clip").unwrap().input.fallback_mode = CaptureMode::Virtual;
    }
    engine.select_slide("b").unwrap();
    let mut scene = lock(&engine.scene);
    scene.render((64, 36)).unwrap();
    assert_eq!(scene.capture_status().media["clip"], CaptureMode::Virtual);
    scene.transition = None;
    scene.render((64, 36)).unwrap();
    assert!(scene.capture_status().media.is_empty());
}

#[test]
fn native_video_preserves_explicit_targets_and_legacy_device_boundaries() {
    use NativeCaptureBackend::*;
    let linux = Some(PipeWirePortal);
    for (kind, id, backend, expected) in [
        (VideoKind::Screen, "screen-0", linux, "portal:screen"),
        (
            VideoKind::Screen,
            "screen-0",
            Some(WindowsGraphicsCapture),
            "wgc:display:primary",
        ),
        (
            VideoKind::Screen,
            "screen-0",
            Some(ScreenCaptureKit),
            "sck:display:primary",
        ),
        (
            VideoKind::Window,
            "window:0x012",
            Some(WindowsGraphicsCapture),
            "wgc:window:0x12",
        ),
        (
            VideoKind::Window,
            "window:0x012",
            Some(ScreenCaptureKit),
            "sck:window:18",
        ),
        (VideoKind::Window, "portal:window", linux, "portal:window"),
        (VideoKind::Window, "sck:window:7", None, "sck:window:7"),
        (VideoKind::Screen, "wgc:display:1", None, "wgc:display:1"),
    ] {
        assert_eq!(
            native_video_target(kind, id, backend).unwrap().to_spec(),
            expected
        );
    }
    for (kind, id) in [
        (VideoKind::Window, "window:0x12"),
        (VideoKind::Window, "wgc:window:0x0"),
        (VideoKind::Window, "portal:screen"),
        (VideoKind::Screen, "x11grab::0"),
        (VideoKind::Screen, "screen-mock"),
        (VideoKind::Screen, "portal:bogus"),
        (VideoKind::Camera, "v4l2:/dev/video0"),
        (VideoKind::Camera, "portal:screen"),
    ] {
        assert_eq!(native_video_target(kind, id, linux), None, "{id}");
    }
    let mut window = VideoInput::new(
        &CaptureDevices::detect(),
        VideoKind::Window,
        "portal:window",
    );
    assert_eq!(window.mode(), CaptureMode::Fallback);
    assert!(window.0.live.is_none());
    assert_eq!(window.frame().unwrap().width, 320);
}

#[test]
fn native_audio_validates_platform_and_does_not_fall_through_to_another_app() {
    let linux = CaptureDevices {
        linux: true,
        ..Default::default()
    };
    let windows = CaptureDevices {
        windows: true,
        ..Default::default()
    };
    let mut source = AudioSourceConfig::new("wasapi:pid:91", "Player");
    source.kind = AudioSourceKind::Application;
    assert_eq!(
        native_audio_target(&windows, &source),
        Some(NativeAudioTarget::WasapiProcess { pid: 91 })
    );
    assert_eq!(native_audio_target(&linux, &source), None);
    for spec in [
        "pipewire:0",
        "pipewire:node:0",
        "pipewire:app:Player",
        "pipewire:default",
    ] {
        source.device_spec = Some(spec.into());
        let target = native_audio_target(&linux, &source).unwrap();
        assert_eq!(
            target.to_spec(),
            if spec == "pipewire:0" {
                "pipewire:node:0"
            } else {
                spec
            }
        );
        assert_eq!(
            audio_fallback(&target, false),
            Some(("pulse", "@DEFAULT_MONITOR@".into()))
        );
        assert_eq!(native_audio_target(&windows, &source), None);
    }
    for spec in [
        "pipewire:4294967295",
        "pipewire:+1",
        "pipewire:app:-bad",
        "wasapi:pid:0",
        "pulse:mic",
    ] {
        source.device_spec = Some(spec.into());
        assert_eq!(native_audio_target(&linux, &source), None);
        assert_eq!(native_audio_target(&windows, &source), None);
    }
    source.device_spec = None;
    let mut input = AudioInput::new(&windows, &source, 48000, 2);
    assert_eq!(input.samples(&windows, 4).unwrap(), [0.; 8]);
    assert_eq!(input.mode(), CaptureMode::Fallback);
    source.kind = AudioSourceKind::Virtual;
    assert_eq!(native_audio_target(&windows, &source), None);
}

#[test]
fn dropping_live_capture_interrupts_a_pending_native_read() {
    use flat_capture::{FrameSink, NativeBackend, NativeCaptureError, NativeSession};
    use std::sync::mpsc;
    struct Backend(mpsc::Sender<()>);
    struct Session(mpsc::Sender<()>);
    impl NativeSession for Session {
        fn stop(&mut self) {
            self.0.send(()).unwrap();
        }
    }
    impl NativeBackend for Backend {
        fn start(
            &mut self,
            _: &NativeCaptureConfig,
            _: FrameSink,
        ) -> Result<Box<dyn NativeSession>, NativeCaptureError> {
            Ok(Box::new(Session(self.0.clone())))
        }
    }
    let (tx, rx) = mpsc::channel();
    let (ready, opened) = mpsc::channel();
    let config = NativeCaptureConfig::new(
        NativeCaptureTarget::parse("portal:screen").unwrap(),
        320,
        180,
        30,
    );
    let live = LiveCapture::native(
        config.start_timeout,
        move || {
            let source = HybridCaptureSource::new(Box::new(Backend(tx)), config, None)?;
            let stop = NativeStop::Video(source.stop_handle());
            Ok((source, stop))
        },
        move |source| {
            ready.send(source.stop_handle()).unwrap();
            source.capture_frame()
        },
        |_: &mut (), _| {},
    )
    .unwrap();
    let stop = opened.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(!stop.is_stopped());
    drop(live);
    assert!(stop.is_stopped());
    rx.recv_timeout(Duration::from_secs(2)).unwrap();
}

#[cfg(unix)]
#[test]
fn pipewire_application_uses_hybrid_ffmpeg_fallback_when_native_is_disabled() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let dir = tempfile::tempdir().unwrap();
    let ffmpeg = dir.path().join("ffmpeg");
    fs::write(
        &ffmpeg,
        r#"#!/bin/sh
printf '%s\n' "$*" > "$0.args"
cat "$0.pcm"
for i in 1 2 3 4 5 6 7 8 9 10; do
    [ -e "$0.stop" ] && exit 0
    sleep 0.25
done
"#,
    )
    .unwrap();
    fs::set_permissions(&ffmpeg, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(
        ffmpeg.with_extension("pcm"),
        0.25_f32.to_le_bytes().repeat(960),
    )
    .unwrap();
    let devices = CaptureDevices {
        linux: true,
        ffmpeg: Some(ffmpeg.to_str().unwrap().into()),
        ..Default::default()
    };
    let mut source = AudioSourceConfig::new("player", "Player");
    source.kind = AudioSourceKind::Application;
    source.device_spec = Some("pipewire:52".into());
    let mut input = AudioInput::new(&devices, &source, 48_000, 2);
    assert_eq!(
        input.native,
        Some(NativeAudioTarget::PipeWireNode { id: 52 })
    );
    input.samples(&devices, 0).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while input.mode() != CaptureMode::Live {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(input.samples(&devices, 480).unwrap(), vec![0.25; 960]);
    fs::write(ffmpeg.with_extension("stop"), []).unwrap();
    assert!(fs::read_to_string(ffmpeg.with_extension("args"))
        .unwrap()
        .contains("-f pulse -i @DEFAULT_MONITOR@"));
}
