use super::*;
use flat_core::{AudioSourceKind, BusRouting, CanvasSpec, Easing, LayerFilter, LayerFilterKind};
#[cfg(unix)]
use std::{path::Path, process::Command, thread, time::Duration};

fn small_preview(engine: &StudioEngine) {
    engine.update_dual_canvas(DualCanvasConfig {
        landscape: CanvasSpec {
            width: 320,
            height: 180,
            ..CanvasSpec::landscape_16_9()
        },
        portrait: CanvasSpec {
            width: 180,
            height: 320,
            ..CanvasSpec::portrait_9_16()
        },
        ..DualCanvasConfig::default()
    });
}

fn decode_preview(preview: &PreviewFrame) -> image::DynamicImage {
    let encoded = preview
        .data_url
        .strip_prefix("data:image/jpeg;base64,")
        .unwrap();
    image::load_from_memory(&STANDARD.decode(encoded).unwrap()).unwrap()
}

#[test]
fn replacing_slides_is_atomic_and_keeps_program_and_audio() {
    let engine = StudioEngine::new();
    let before = engine.get_project();
    let program = engine.set_studio_mode(true).program_slide;
    let slide = Slide::new("edit", "Edited");
    assert!(engine.replace_slides(vec![slide.clone(), slide.clone()], "edit").is_err());
    assert_eq!(engine.get_project(), before);
    engine.replace_slides(vec![slide.clone()], "edit").unwrap();
    assert_eq!(engine.get_project().slides, vec![slide]);
    assert_eq!(engine.get_project().audio_sources, before.audio_sources);
    assert_eq!(engine.get_studio_mode().program_slide, program);
    engine.replace_slides(Vec::new(), "").unwrap();
    assert!(engine.get_project().slides.is_empty());
}

#[test]
fn startup_has_three_empty_scenes_and_default_audio() {
    let engine = StudioEngine::new();
    let project = engine.get_project();
    assert_eq!(project, Project::starter());
    assert_eq!(project.name, "Flat Stream");
    assert_eq!(
        project
            .slides
            .iter()
            .map(|slide| slide.id.as_str())
            .collect::<Vec<_>>(),
        ["scene-main", "scene-standby", "scene-ending"]
    );
    assert!(project.slides.iter().all(|slide| slide.layers.is_empty()));
    assert_eq!(
        project
            .audio_sources
            .iter()
            .map(|source| source.kind)
            .collect::<Vec<_>>(),
        [AudioSourceKind::Microphone, AudioSourceKind::SystemAudio]
    );
    assert!(project.comments.is_empty());
}

#[test]
fn preset_switch_and_project_round_trip() {
    let engine = StudioEngine::new();
    assert_eq!(
        engine.apply_preset(PresetKind::GameStream).unwrap(),
        Project::from_preset(PresetKind::GameStream)
    );
    let talk = engine.apply_preset(PresetKind::TalkCamera).unwrap();
    assert_eq!(talk, Project::from_preset(PresetKind::TalkCamera));
    let json = engine.export_project_json().unwrap();
    engine.apply_preset(PresetKind::TechPresentation).unwrap();
    assert_eq!(engine.import_project_json(&json).unwrap(), talk);
}

#[test]
fn adding_and_updating_layers_reject_duplicate_filter_ids() {
    let engine = StudioEngine::new();
    engine.apply_preset(PresetKind::GameStream).unwrap();
    let project = engine.get_project();
    let slide = &project.slides[0];
    let mut layer = slide.layers[0].clone();
    layer.filters = vec![
        LayerFilter {
            id: "duplicate".into(),
            enabled: true,
            kind: LayerFilterKind::Sharpen { amount: 0.5 },
        },
        LayerFilter {
            id: "duplicate".into(),
            enabled: false,
            kind: LayerFilterKind::Flip {
                horizontal: false,
                vertical: false,
            },
        },
    ];
    let mut new_layer = layer.clone();
    new_layer.id = "new-layer".into();

    assert_eq!(
        engine.add_layer(&slide.id, new_layer).unwrap_err(),
        "invalid project: Duplicate filter id 'duplicate' in layer 'new-layer'"
    );
    let message = format!(
        "invalid project: Duplicate filter id 'duplicate' in layer '{}'",
        layer.id
    );
    assert_eq!(engine.update_layer(&slide.id, layer).unwrap_err(), message);
    assert_eq!(engine.get_project(), project);
}

#[test]
fn magic_move_preview_interpolates_and_finishes() {
    let engine = StudioEngine::new();
    small_preview(&engine);
    let target = engine.get_project().slides[1].id.clone();
    engine
        .update_transition(&target, MagicMoveTransition::new(30_000, Easing::Linear))
        .unwrap();
    engine.select_slide(&target).unwrap();
    let frame = engine.render_preview_frame(false).unwrap();
    assert!(frame.interpolating);
    assert_eq!(decode_preview(&frame).width(), 320);
    engine
        .update_transition(&target, MagicMoveTransition::new(0, Easing::Linear))
        .unwrap();
    assert!(!engine.render_preview_frame(false).unwrap().interpolating);
}

#[test]
fn preview_render_size_caps_the_long_edge_and_rounds_the_short_edge() {
    for (size, expected) in [
        ((1920, 1080), (960, 540)),
        ((1080, 1920), (540, 960)),
        ((320, 180), (320, 180)),
        ((180, 320), (180, 320)),
        ((960, 540), (960, 540)),
        ((959, 539), (959, 539)),
        ((1920, 1083), (960, 542)),
        ((1085, 1920), (542, 960)),
        ((u32::MAX, 1), (960, 2)),
        ((1, u32::MAX), (2, 960)),
        ((1920, 0), (1920, 0)),
        ((0, 1920), (0, 1920)),
    ] {
        assert_eq!(preview_render_size(size), expected, "{size:?}");
    }
}

#[test]
fn fullhd_project_renders_a_smaller_preview_and_keeps_fullhd_output() {
    let engine = StudioEngine::new();
    let preview = engine.render_preview_frame(false).unwrap();
    assert_eq!((preview.width, preview.height), (960, 540));
    let image = decode_preview(&preview);
    assert_eq!((image.width(), image.height()), (960, 540));

    engine.set_studio_mode(true);
    let program = engine.render_monitor(false, true).unwrap();
    assert_eq!((program.width, program.height), (1920, 1080));

    let project = engine.get_project();
    let canvas = project.dual_canvas.landscape;
    assert_eq!((canvas.width, canvas.height), (1920, 1080));
    let output = OutputPipeline::config(&project.output).unwrap();
    assert_eq!((output.width, output.height), (1920, 1080));
}

#[test]
fn raw_monitor_packet_matches_frontend_fixture() {
    let zoom = SmartZoomConfig {
        enabled: true,
        scale: 2.0,
        focus_x: 0.25,
        focus_y: 0.75,
        smoothing: 0.5,
    };
    let frame = Frame::from_rgba(2, 1, vec![255, 0, 0, 128, 0, 255, 0, 255]).unwrap();
    let packet = MonitorFrame {
        frame: frame.clone(),
        interpolating: true,
        privacy_masked: true,
        zoom_override: Some(zoom),
    }
    .into_raw_packet()
    .unwrap();
    // Same bytes as the fixture in previewRaw.test.tsx.
    assert_eq!(
        packet,
        [
            70, 83, 80, 82, 1, 15, 36, 0, 2, 0, 0, 0, 1, 0, 0, 0, 8, 0, 0, 0,
            0, 0, 0, 64, 0, 0, 128, 62, 0, 0, 64, 63, 0, 0, 0, 63,
            255, 0, 0, 128, 0, 255, 0, 255,
        ],
    );
    let packet = MonitorFrame {
        frame,
        interpolating: false,
        privacy_masked: false,
        zoom_override: None,
    }
    .into_raw_packet()
    .unwrap();
    assert_eq!(packet[5], 0);
    assert_eq!(&packet[20..36], &[0; 16]);
}

#[test]
fn raw_monitor_packet_rejects_invalid_frame_and_zoom_fields() {
    let packet = |frame, zoom_override| {
        MonitorFrame { frame, zoom_override, interpolating: false, privacy_masked: false }
            .into_raw_packet()
    };
    for (width, height, len) in [
        (0, 1, 0), (1, 0, 0), (961, 1, 0), (1, 961, 0), (u32::MAX, u32::MAX, 0),
        (2, 1, 7), (2, 1, 9),
    ] {
        assert!(packet(Frame { width, height, data: vec![0; len] }, None).is_err());
    }
    let zoom = SmartZoomConfig::default();
    for invalid in [
        SmartZoomConfig { scale: f32::NAN, ..zoom },
        SmartZoomConfig { scale: 3.1, ..zoom },
        SmartZoomConfig { focus_x: -0.1, ..zoom },
        SmartZoomConfig { focus_y: f32::INFINITY, ..zoom },
        SmartZoomConfig { smoothing: 0.01, ..zoom },
    ] {
        assert!(packet(Frame::new(1, 1), Some(invalid)).is_err());
    }
}

#[test]
fn raw_monitor_renders_both_orientations_and_keeps_program_output_fullhd() {
    let engine = StudioEngine::with_capture_devices(Default::default());
    let mut on_air = Slide::new("on-air", "On air");
    on_air.background = "#ff0000".into();
    let mut preview = Slide::new("preview", "Preview");
    preview.background = "#0000ff".into();
    preview.transition.duration_ms = 0;
    engine.replace_slides(vec![on_air, preview], "on-air").unwrap();
    engine.set_studio_mode(true);
    engine.select_slide("preview").unwrap();

    for (program, color) in [(false, [0, 0, 255, 255]), (true, [255, 0, 0, 255])] {
        for (vertical, (width, height)) in [(false, (960u32, 540u32)), (true, (540, 960))] {
            let packet = engine.render_monitor_raw(vertical, program).unwrap();
            assert_eq!(&packet[8..12], &width.to_le_bytes());
            assert_eq!(&packet[12..16], &height.to_le_bytes());
            assert_eq!(packet.len(), 36 + (width * height * 4) as usize);
            assert_eq!(&packet[36..40], &color);
        }
    }

    let config = OutputPipeline::config(&engine.get_project().output).unwrap();
    assert_eq!((config.width, config.height, config.fps), (1920, 1080, 60));
    // Recording and streaming use the full-size PROGRAM compositor.
    let (output, _) = lock(&engine.scene)
        .render_program_dual(Some((config.width, config.height)), None)
        .unwrap();
    let output = output.unwrap();
    assert_eq!((output.width, output.height), (1920, 1080));
    assert_eq!(output.pixel(0, 0), Some([255, 0, 0, 255]));
    let jpeg = engine.render_monitor(false, true).unwrap();
    assert_eq!((jpeg.width, jpeg.height), (1920, 1080));
    let expected = STANDARD.encode(output.encode_jpeg(80).unwrap());
    assert!(jpeg.data_url == format!("data:image/jpeg;base64,{expected}"));
}

#[test]
fn raw_monitors_carry_transition_mask_and_zoom_metadata() {
    let engine = effect_test_engine();
    small_preview(&engine);
    engine.set_studio_mode(true);
    let mut target = Slide::new("target", "Target");
    target.transition = MagicMoveTransition::new(30_000, Easing::Linear);
    engine.add_slide(target).unwrap();
    engine.select_slide("target").unwrap();
    assert!(engine.transition_to_program(None, None).transitioning);
    {
        let mut scene = lock(&engine.scene);
        scene.os_privacy_masked = true;
        scene.project.smart_zoom.enabled = true;
        scene.os_smart_zoom_override = Some(SmartZoomConfig::default());
    }
    for program in [false, true] {
        let packet = engine.render_monitor_raw(false, program).unwrap();
        assert_eq!(packet[5], 0b0111);
        assert_eq!(&packet[20..24], &2.0f32.to_le_bytes());
    }
    {
        let mut scene = lock(&engine.scene);
        scene.program_transition.as_mut().unwrap().started -= std::time::Duration::from_secs(31);
        scene.project.smart_zoom.enabled = false;
        scene.project.privacy_guard.enabled = false;
    }
    let packet = engine.render_monitor_raw(false, true).unwrap();
    assert_eq!(packet[5], 0);
    assert_eq!(&packet[20..36], &[0; 16]);
}

#[test]
fn raw_monitors_scale_privacy_blur_for_fullhd_projects() {
    let engine = effect_test_engine();
    engine.set_studio_mode(true);
    let mut expected = lock(&engine.scene).render((960, 540)).unwrap().0;
    flat_render::renderer::apply_scaled_privacy_blur(&mut expected, 4, 0.5);
    lock(&engine.scene).os_privacy_masked = true;
    for program in [false, true] {
        let packet = engine.render_monitor_raw(false, program).unwrap();
        assert_eq!(packet[5], 2);
        assert!(&packet[36..] == expected.data.as_slice(), "program={program}");
    }
}

#[test]
fn preview_encodes_both_canvas_sizes_and_live_capture() {
    let engine = StudioEngine::new();
    small_preview(&engine);
    let slide = Slide::new("bars", "Color bars").with_layers(vec![Layer::new(
        "bars",
        "Bars",
        LayerKind::Screen {
            source_id: "color-bars".into(),
        },
    )]);
    engine.add_slide(slide).unwrap();
    engine
        .update_transition("bars", MagicMoveTransition::new(0, Easing::Linear))
        .unwrap();
    engine.select_slide("bars").unwrap();
    for (vertical, expected) in [(false, (320, 180)), (true, (180, 320))] {
        let frame = engine.render_preview_frame(vertical).unwrap();
        assert_eq!((frame.width, frame.height), expected);
        assert_eq!(
            (
                decode_preview(&frame).width(),
                decode_preview(&frame).height()
            ),
            expected
        );
    }
    let image = decode_preview(&engine.render_preview_frame(false).unwrap()).to_rgb8();
    let left = image.get_pixel(60, 55);
    let right = image.get_pixel(220, 55);
    assert_ne!(left, right);
    assert!(left[0] > 180 && left[1] > 180 && left[2] < 70);
    assert!(right[0] > 180 && right[1] < 70 && right[2] < 70);
}

#[test]
fn pinning_changes_the_composite_and_persists_in_the_project() {
    let engine = StudioEngine::new();
    engine.apply_preset(PresetKind::GameStream).unwrap();
    small_preview(&engine);
    let render = || lock(&engine.scene).render((320, 180)).unwrap().0;
    let before = render();
    assert!(!engine.pin_comment("comment-1", false).unwrap().pinned);
    let after = render();
    // The preset pin occupies the top-left corner, away from the mock cursor.
    assert_ne!(before.pixel(12, 12), after.pixel(12, 12));
    let comment = engine.simulate_comment();
    assert!(engine.pin_comment(&comment.id, true).unwrap().pinned);
    assert!(engine
        .get_project()
        .comments
        .iter()
        .any(|item| item.id == comment.id && item.pinned));
}

#[test]
fn hidden_preset_comment_stays_off_the_composite_while_pinned() {
    let engine = StudioEngine::new();
    engine.apply_preset(PresetKind::GameStream).unwrap();
    let (id, mut pin) = {
        let mut scene = lock(&engine.scene);
        let slide = &mut scene.project.slides[0];
        slide
            .layers
            .retain(|layer| matches!(layer.kind, LayerKind::CommentPin { .. }));
        (slide.id.clone(), slide.layers[0].clone())
    };
    let render = || lock(&engine.scene).render((320, 180)).unwrap().0;
    let visible = render();
    pin.transform.visible = false;
    engine.update_layer(&id, pin).unwrap();
    assert!(engine.get_project().comments[0].pinned);
    let hidden = render();
    engine.pin_comment("comment-1", false).unwrap();
    assert_eq!(hidden, render());
    assert_ne!(visible, hidden);
}

#[test]
fn subtitle_is_rendered_hidden_restored_and_cleared() {
    let engine = StudioEngine::new();
    let blank =
        Slide::new("blank", "Blank").with_transition(MagicMoveTransition::new(0, Easing::Linear));
    engine.add_slide(blank).unwrap();
    engine.select_slide("blank").unwrap();
    let render = || lock(&engine.scene).render((320, 180)).unwrap().0;
    let before = render();
    engine.push_subtitle(SubtitleEntry {
        id: "sub".into(),
        text: "Live subtitle".into(),
        ..SubtitleEntry::default()
    });
    let visible = render();
    assert_ne!(before, visible);
    assert!(!engine.toggle_subtitle_overlay(None));
    assert_eq!(render(), before);
    assert!(engine.toggle_subtitle_overlay(Some(true)));
    assert_eq!(render(), visible);
    engine.clear_subtitle();
    assert_eq!(render(), before);
}

#[test]
fn whisper_status_reports_and_serializes_the_live_subtitle_display() {
    use serde_json::{json, to_value};

    let engine = StudioEngine::new();
    let assert_status = |expected, expected_json| {
        let status = engine.get_whisper_status();
        assert_eq!(status.live_subtitle, expected);
        assert_eq!(to_value(status).unwrap()["liveSubtitle"], expected_json);
    };

    assert_status(LiveSubtitleState::Slide, json!({"state": "slide"}));

    let entry = engine.push_subtitle(SubtitleEntry {
        id: "first".into(),
        text: "First subtitle".into(),
        ..SubtitleEntry::default()
    });
    assert_status(
        LiveSubtitleState::Live {
            entry: entry.clone(),
        },
        json!({"state": "live", "entry": entry}),
    );

    engine.clear_subtitle();
    assert_eq!(engine.get_project().subtitles, vec![entry]);
    assert_status(LiveSubtitleState::Cleared, json!({"state": "cleared"}));

    let entry = engine.push_subtitle(SubtitleEntry {
        id: "second".into(),
        text: "Second subtitle".into(),
        ..SubtitleEntry::default()
    });
    assert_status(
        LiveSubtitleState::Live {
            entry: entry.clone(),
        },
        json!({"state": "live", "entry": entry}),
    );
}

#[test]
fn hidden_subtitle_layer_suppresses_the_generated_fallback() {
    let engine = StudioEngine::new();
    let mut layer = Layer::new(
        "sub-layer",
        "Subtitle",
        LayerKind::SubtitleOverlay {
            text: String::new(),
            language: None,
        },
    )
    .with_transform(Transform::new(80.0, 800.0, 1_760.0, 200.0));
    layer.transform.visible = false;
    let slide = Slide::new("hidden-sub", "Hidden subtitle")
        .with_layers(vec![layer])
        .with_transition(MagicMoveTransition::new(0, Easing::Linear));
    engine.add_slide(slide).unwrap();
    engine.select_slide("hidden-sub").unwrap();
    let render = || lock(&engine.scene).render((320, 180)).unwrap().0;
    let before = render();
    engine.push_subtitle(SubtitleEntry {
        id: "sub".into(),
        text: "SECRET".into(),
        ..SubtitleEntry::default()
    });
    // 非表示の字幕レイヤーがあれば、自動生成の字幕オーバーレイで SECRET が出てはならない
    assert_eq!(render(), before);
}

#[test]
fn generated_live_subtitle_is_covered_by_privacy_mask() {
    let engine = StudioEngine::new();
    engine.apply_preset(PresetKind::GameStream).unwrap();
    let mut mask = Layer::new(
        "mask",
        "Privacy mask",
        LayerKind::ColorCard {
            color: "#000".into(),
        },
    )
    .with_transform(Transform::new(350.0, 765.0, 1_220.0, 315.0));
    mask.transform.blur_radius = 12.0;
    mask.transform.z_index = 100_000;
    let slide = Slide::new("masked", "Masked")
        .with_layers(vec![mask.clone()])
        .with_transition(MagicMoveTransition::new(0, Easing::Linear));
    engine.add_slide(slide).unwrap();
    engine.select_slide("masked").unwrap();
    engine.pin_comment("comment-1", false).unwrap();

    let render = || lock(&engine.scene).render((320, 180)).unwrap().0;
    let masked = render();
    engine.push_subtitle(SubtitleEntry {
        id: "sub".into(),
        text: "Private live subtitle".into(),
        ..SubtitleEntry::default()
    });
    assert_eq!(render(), masked);

    mask.transform.z_index = 50;
    engine.update_layer("masked", mask.clone()).unwrap();
    assert_eq!(render(), masked);

    mask.transform.visible = false;
    engine.update_layer("masked", mask).unwrap();
    let visible = render();
    engine.clear_subtitle();
    assert_ne!(render(), visible);
}

#[test]
fn meters_follow_the_three_bus_routes() {
    let engine = StudioEngine::new();
    for source in engine.get_audio_state() {
        engine.remove_audio_source(&source.id).unwrap();
    }
    let mut source = AudioSourceConfig::new("test", "Test Tone");
    source.buses = BusRouting::all();
    engine.add_audio_source(source.clone()).unwrap();
    let meters = engine.poll_audio_meters().unwrap();
    assert!(meters.sources["test"].peak_db > -60.0);
    assert!(meters.monitor.peak_db > -60.0);
    assert!(meters.stream.peak_db > -60.0);
    assert!(meters.record.peak_db > -60.0);

    source.buses = BusRouting {
        monitor: true,
        stream: false,
        record: true,
    };
    engine.update_audio_source(source).unwrap();
    let meters = engine.poll_audio_meters().unwrap();
    assert_eq!(meters.stream, flat_audio::silence_meter());
    assert!(meters.monitor.peak_db > -60.0 && meters.record.peak_db > -60.0);
}

#[cfg(unix)]
fn assert_mp4(path: &Path, width: u32, height: u32) {
    assert!(std::fs::metadata(path).unwrap().len() > 500);
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_name,width,height",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let streams = String::from_utf8(output.stdout).unwrap();
    assert!(
        streams
            .lines()
            .any(|line| line == format!("h264,{width},{height}")),
        "{streams}"
    );
    assert!(streams.lines().any(|line| line == "aac"), "{streams}");
}

#[cfg(unix)]
#[test]
fn records_half_a_second_and_exports_portrait_highlight() {
    let engine = StudioEngine::new();
    let dir = tempfile::tempdir().unwrap();
    let recording = dir.path().join("studio.mp4");
    let clip = dir.path().join("highlight.mp4");
    engine
        .update_output_config(OutputConfig {
            width: 160,
            height: 90,
            fps: 10,
            ..OutputConfig::default()
        })
        .unwrap();

    assert!(
        engine
            .start_recording(Some(recording.clone()))
            .unwrap()
            .live
    );
    thread::sleep(Duration::from_millis(500));
    let marker = engine
        .add_highlight_marker(HighlightMarker {
            id: "play".into(),
            duration_ms: 300,
            ..HighlightMarker::default()
        })
        .unwrap();
    let stats = engine.stop_recording().unwrap();
    assert!(!stats.live);
    assert!(stats.video_frames >= 4, "{stats:?}");
    assert_eq!(stats.video_frames, stats.audio_blocks);
    assert!(!engine.get_project().output.record_enabled);
    assert_mp4(&recording, 160, 90);

    let info = engine
        .export_highlight_clip(clip.clone(), true, Some(&marker.id))
        .unwrap();
    assert_eq!(info.frame_count, 3);
    assert_eq!(info.duration_ms, 300);
    assert_mp4(&clip, 90, 160);
}

#[cfg(unix)]
#[test]
fn immediate_stop_finalizes_recording() {
    let engine = StudioEngine::new();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("immediate.mp4");
    engine
        .update_output_config(OutputConfig {
            width: 160,
            height: 90,
            fps: 1,
            ..OutputConfig::default()
        })
        .unwrap();
    engine.start_recording(Some(path.clone())).unwrap();
    assert!(engine
        .export_highlight_clip(path.clone(), false, None)
        .unwrap_err()
        .contains("active recording"));
    let stats = engine.stop_recording().unwrap();
    assert_eq!(stats.video_frames, 1);
    assert_mp4(&path, 160, 90);
}

#[test]
fn studio_preview_edits_are_isolated_until_cut_and_disable_restores_live() {
    let engine = StudioEngine::new();
    let mut slide = Slide::new("studio", "Studio");
    slide.transition.duration_ms = 0;
    engine.add_slide(slide).unwrap();
    engine.select_slide("studio").unwrap();
    let program = || lock(&engine.scene).render_program((320, 180)).unwrap().0;
    let preview = || lock(&engine.scene).render((320, 180)).unwrap().0;
    let before = program();
    assert_eq!(engine.set_studio_mode(true).program_slide_id, "studio");
    let card = Layer::new("card", "Card", LayerKind::ColorCard { color: "#ff0000".into() })
        .with_transform(Transform::new(0.0, 0.0, 900.0, 600.0));
    engine.add_layer("studio", card).unwrap();
    let edited = preview();
    assert_ne!(edited, before);
    assert_eq!(program(), before);
    let cut = engine.transition_to_program(Some(0), None);
    assert!(!cut.transitioning);
    assert_eq!(cut.program_slide.unwrap().layers.len(), 1);
    assert_eq!(program(), edited);
    engine.delete_layer("studio", "card").unwrap();
    assert_eq!(program(), edited);
    assert!(engine.set_studio_mode(false).program_slide.is_none());
    assert_eq!(program(), before);
    assert_eq!(program(), preview());
}

#[test]
fn studio_take_survives_preview_deletion_and_resets_on_project_change() {
    let engine = StudioEngine::new();
    let project = engine.get_project();
    engine.set_studio_mode(true);
    let target = &project.slides[1];
    engine.select_slide(&target.id).unwrap();
    let take = engine.transition_to_program(Some(30_000), Some(Easing::Linear));
    assert!(take.transitioning);
    assert_eq!(take.program_slide.as_ref(), Some(target));
    engine.delete_slide(&target.id).unwrap();
    let mut scene = lock(&engine.scene);
    assert!(scene.render_program((320, 180)).unwrap().1);
    scene.program_transition.as_mut().unwrap().started -= std::time::Duration::from_secs(31);
    assert_eq!(scene.sample_program(), (target.clone(), false));
    drop(scene);
    let next = engine.apply_preset(PresetKind::TalkCamera).unwrap();
    assert_eq!(engine.get_studio_mode().program_slide.as_ref(), next.slides.first());
    engine.import_project_json(&project.to_json().unwrap()).unwrap();
    assert_eq!(engine.get_studio_mode().program_slide.as_ref(), project.slides.first());
}

#[test]
fn timed_take_renders_intermediate_and_final_frames_from_frozen_layers() {
    let engine = StudioEngine::new();
    let mut card = Layer::new(
        "card",
        "Card",
        LayerKind::ColorCard { color: "#ff0000".into() },
    )
    .with_transform(Transform::new(0.0, 0.0, 300.0, 300.0));
    let slide = Slide::new("take", "Take")
        .with_layers(vec![card.clone()])
        .with_transition(MagicMoveTransition::new(0, Easing::Linear));
    engine.add_slide(slide).unwrap();
    engine.select_slide("take").unwrap();
    engine.set_studio_mode(true);
    let program = || lock(&engine.scene).render_program((320, 180)).unwrap();
    let start = program().0;
    engine.update_transition("take", MagicMoveTransition::new(30_000, Easing::Linear)).unwrap();
    card.transform.x = 1200.0;
    engine.update_layer("take", card.clone()).unwrap();
    let target = lock(&engine.scene).render((320, 180)).unwrap().0;
    assert_eq!(program().0, start);
    assert!(engine.transition_to_program(None, None).transitioning);
    card.transform.x = 50.0;
    engine.update_layer("take", card).unwrap();
    let advance = || {
        lock(&engine.scene).program_transition.as_mut().unwrap().started -=
            std::time::Duration::from_secs(15);
    };
    advance();
    let (mid, interpolating) = program();
    assert!(interpolating);
    assert_ne!(mid, start);
    assert_ne!(mid, target);
    advance();
    assert_eq!(program(), (target, false));
    assert!(!engine.get_studio_mode().transitioning);
}

#[test]
fn guest_frame_reaches_preview_and_disconnect_restores_card() {
    let engine = StudioEngine::new();
    small_preview(&engine);
    let guest = Layer::new("g", "Guest", LayerKind::Guest {
        room_id: "demo".into(), guest_name: "Alice".into(), invite_url: String::new(),
        audio_enabled: true, muted: false,
    }).with_transform(Transform::new(0.0, 0.0, 1920.0, 1080.0));
    engine.replace_slides(vec![Slide::new("s", "s").with_layers(vec![guest])], "s").unwrap();
    let preview = || engine.render_preview_frame(false).unwrap();
    let card = preview();
    let jpeg = Frame::filled(16, 16, [255; 4]).encode_jpeg(85).unwrap();
    engine.set_guest_frame("demo".into(), Some(STANDARD.encode(jpeg))).unwrap();
    assert!(decode_preview(&preview()).to_rgb8().get_pixel(100, 100)[0] > 240);
    engine.set_guest_frame("demo".into(), None).unwrap();
    assert_eq!(preview().data_url, card.data_url);
}

#[test]
fn obs_import_selects_current_scene_and_respects_replay() {
    let engine = StudioEngine::new();
    let json = include_str!("../../../src/test/fixtures/obs-collection.json");
    let original = engine.get_project();
    engine.start_replay_buffer().unwrap();
    let error = engine.import_obs_collection(json).unwrap_err();
    assert!(error.contains("Stop recording"));
    engine.stop_replay_buffer().unwrap();
    assert_eq!(engine.get_project(), original);
    assert!(engine.import_obs_collection("{").is_err());
    assert_eq!(engine.get_project(), original);
    let result = engine.import_obs_collection(json).unwrap();
    assert_eq!(result.project, engine.get_project());
    assert_eq!(result.project.slides[0].name, "本番");
    assert_eq!(engine.selected_slide_id(), Some(result.project.slides[0].id.clone()));
}

#[test]
fn replay_starts_os_monitor_only_when_privacy_guard_is_enabled() {
    let engine = StudioEngine::with_capture_devices(Default::default());
    engine.start_replay_buffer().unwrap();
    assert!(!lock(&engine.os_monitor).status().running);
    engine.stop_replay_buffer().unwrap();

    let mut project = engine.get_project();
    project.privacy_guard.enabled = true;
    engine.import_project_json(&project.to_json().unwrap()).unwrap();
    assert!(!lock(&engine.os_monitor).status().running);
    engine.start_replay_buffer().unwrap();
    assert!(lock(&engine.os_monitor).status().running);
    engine.stop_replay_buffer().unwrap();
}

#[cfg(not(windows))]
#[test]
fn simulated_monitor_masks_program_and_stop_restores_pixels() {
    use crate::os_hooks::OsSnapshot;

    let engine = StudioEngine::with_capture_devices(Default::default());
    let mut slide = Slide::new("test", "Test");
    slide.background = "#ffffff".into();
    engine.replace_slides(vec![slide], "test").unwrap();
    engine.set_studio_mode(true);
    {
        let mut scene = lock(&engine.scene);
        scene.project.canvas_width = 64;
        scene.project.canvas_height = 36;
        scene.project.privacy_guard.enabled = true;
    }
    let render = || lock(&engine.scene).render_program((64, 36)).unwrap().0;
    let original = render();
    let mut monitor = lock(&engine.os_monitor);
    assert!(!monitor.start().supported);
    let status = monitor.simulate_event(OsSnapshot {
        foreground_title: Some("Editor - .env".into()),
        ..Default::default()
    });
    assert!(status.privacy_masked);
    let mut expected = original.clone();
    flat_render::apply_privacy_blur(&mut expected, 24);
    assert_ne!(original, expected);
    assert_eq!(render(), expected);
    assert!(!monitor.stop().running);
    assert_eq!(render(), original);
}

fn effect_test_engine() -> StudioEngine {
    let engine = StudioEngine::with_capture_devices(Default::default());
    let mut slide = Slide::new("test", "Test").with_layers(vec![Layer::new(
        "white",
        "White",
        LayerKind::ColorCard { color: "#ffffff".into() },
    )
    .with_transform(Transform::new(960.0, 0.0, 960.0, 1080.0))]);
    slide.background = "#000000".into();
    engine.replace_slides(vec![slide], "test").unwrap();
    {
        let mut scene = lock(&engine.scene);
        scene.project.privacy_guard.enabled = true;
        scene.project.privacy_guard.blur_strength = 4;
        scene.project.keystroke_overlay.enabled = true;
        scene.project.keystroke_overlay.font_size = 14;
        scene.project.keystroke_overlay.position = "bottom_left".into();
        scene.project.keystroke_overlay.fade_ms = 5000;
    }
    engine
}

#[test]
fn fullhd_preview_halves_privacy_blur_and_keystroke_glyphs() {
    let engine = effect_test_engine();
    let expected = {
        let mut scene = lock(&engine.scene);
        assert_eq!(scene.canvas(false), (1920, 1080));
        let mut frame = scene.render((960, 540)).unwrap().0;
        flat_render::renderer::draw_scaled_keystroke_hud_at(
            &mut frame,
            "A",
            &scene.project.keystroke_overlay,
            0,
            0.5,
        );
        flat_render::renderer::apply_scaled_privacy_blur(&mut frame, 4, 0.5);
        scene.os_privacy_masked = true;
        scene.keystroke = Some(("A".into(), Instant::now()));
        frame
    };
    let preview = engine.render_preview_frame(false).unwrap();
    assert_eq!((preview.width, preview.height), (960, 540));
    let encoded = STANDARD.encode(expected.encode_jpeg(75).unwrap());
    assert!(preview.data_url == format!("data:image/jpeg;base64,{encoded}"));
}

#[test]
fn direct_and_program_renders_keep_full_size_effects_at_720p() {
    let engine = effect_test_engine();
    let mut scene = lock(&engine.scene);
    let size = (1280, 720);
    let mut expected = scene.render(size).unwrap().0;
    flat_render::renderer::draw_keystroke_hud(&mut expected, "A", &scene.project.keystroke_overlay);
    flat_render::apply_privacy_blur(&mut expected, 4);
    scene.os_privacy_masked = true;
    for program in [false, true] {
        scene.keystroke = Some(("A".into(), Instant::now()));
        let (frame, _) = if program {
            scene.render_program(size)
        } else {
            scene.render(size)
        }
        .unwrap();
        assert!(frame == expected, "program={program}");
    }
}

fn guest_engine() -> StudioEngine {
    let engine = StudioEngine::new();
    small_preview(&engine);
    let layers = ["a", "b", "c", "d", "e"].into_iter().map(|id|
        Layer::new(id, id, LayerKind::Guest {
            room_id: id.into(), guest_name: id.into(), invite_url: String::new(),
            audio_enabled: true, muted: false,
        }).with_transform(Transform::new(0., 0., 1920., 1080.))
    ).collect();
    engine.replace_slides(vec![Slide::new("s", "s").with_layers(layers)], "s").unwrap();
    engine
}

#[test]
fn fullhd_guest_frame_reaches_preview() {
    let engine = guest_engine();
    let jpeg = Frame::filled(1920, 1080, [255, 0, 0, 255]).encode_jpeg(80).unwrap();
    engine.set_guest_frame("e".into(), Some(STANDARD.encode(jpeg))).unwrap();
    let rgb = decode_preview(&engine.render_preview_frame(false).unwrap()).to_rgb8();
    let pixel = rgb.get_pixel(100, 100);
    assert!(pixel[0] > 240 && pixel[1] < 15 && pixel[2] < 15);
}

#[test]
fn guest_frame_base64_limit_is_exact() {
    let engine = guest_engine();
    let mut jpeg = Frame::filled(8, 8, [255; 4]).encode_jpeg(80).unwrap();
    jpeg.resize(3_000_000, 0);
    let mut data = STANDARD.encode(jpeg);
    assert_eq!(data.len(), 4_000_000);
    engine.set_guest_frame("a".into(), Some(data.clone())).unwrap();
    assert!(lock(&engine.scene).guest_frames.contains_key("a"));
    data.push('a');
    assert_eq!(engine.set_guest_frame("a".into(), Some(data)).unwrap_err(),
        "Guest frame too large");
}

#[test]
fn unknown_guest_room_skips_decode() {
    let engine = StudioEngine::new();
    engine.set_guest_frame("missing".into(), Some("!".into())).unwrap();
    assert!(lock(&engine.scene).guest_frames.is_empty());
}

#[test]
fn stale_guest_frame_is_not_committed() {
    let engine = guest_engine();
    let mut scene = lock(&engine.scene);
    let epoch = scene.project_epoch;
    scene.project_epoch += 1;
    scene.commit_guest_frame("a".into(), epoch, Frame::filled(1, 1, [255; 4])).unwrap();
    assert!(scene.guest_frames.is_empty());
    scene.project.slides[0].layers.clear();
    scene.commit_guest_frame("a".into(), epoch + 1, Frame::filled(1, 1, [255; 4])).unwrap();
    assert!(scene.guest_frames.is_empty());
}

#[test]
fn guest_frame_storage_is_bounded() {
    let engine = guest_engine();
    let jpeg = STANDARD.encode(Frame::filled(8, 8, [255; 4]).encode_jpeg(80).unwrap());
    let push = |id: &str| engine.set_guest_frame(id.into(), Some(jpeg.clone()));
    for id in ["a", "b", "c", "d", "a"] { push(id).unwrap(); }
    assert_eq!(push("e").unwrap_err(), "Guest frame limit reached");
    lock(&engine.scene).guest_frames.get_mut("a").unwrap().0 -= std::time::Duration::from_secs(4);
    push("e").unwrap();
    let scene = lock(&engine.scene);
    assert_eq!(scene.guest_frames.len(), 4);
    assert!(!scene.guest_frames.contains_key("a"));
}

fn studio_pair() -> StudioEngine {
    let engine = StudioEngine::new();
    let mut a = Slide::new("a", "A");
    a.background = "#ff0000".into();
    let mut b = Slide::new("b", "B");
    b.background = "#0000ff".into();
    b.transition.kind = TransitionKind::Cut;
    engine
        .replace_slides(vec![a, b, Slide::new("c", "C")], "a")
        .unwrap();
    engine.set_studio_mode(true);
    engine.select_slide("b").unwrap();
    engine
}

fn take_fade(engine: &StudioEngine) {
    let state = engine.transition_to_program_with_options(
        Some(300),
        Some(Easing::Linear),
        Some(TransitionKind::Fade),
        true,
    );
    assert!(state.transitioning);
    assert_eq!(
        state.program_slide.unwrap().transition.kind,
        TransitionKind::Cut
    );
    assert_eq!(engine.selected_slide_id().as_deref(), Some("b"));
}

#[test]
fn renaming_preview_preserves_the_swap_and_program_snapshot() {
    let engine = studio_pair();
    take_fade(&engine);
    engine.rename_slide("b", "Renamed".into()).unwrap();
    lock(&engine.scene).program_transition.as_mut().unwrap().started =
        Instant::now() - std::time::Duration::from_millis(300);
    let mode = engine.get_studio_mode();
    assert_eq!(mode.selected_slide_id.as_deref(), Some("a"));
    assert_eq!(mode.program_slide.unwrap().name, "B");
    assert_eq!(engine.get_project().slide("b").unwrap().name, "Renamed");
}

#[test]
fn fade_swaps_after_program_sampling_and_cut_swaps_immediately() {
    let engine = studio_pair();
    take_fade(&engine);
    {
        let mut scene = lock(&engine.scene);
        let mut sample = |ms| {
            scene.program_transition.as_mut().unwrap().started =
                Instant::now() - std::time::Duration::from_millis(ms);
            scene.render_program((8, 4)).unwrap().0.pixel(0, 0).unwrap()
        };
        let [r, g, b, a] = sample(150);
        assert!((115..=140).contains(&r) && (115..=140).contains(&b));
        assert_eq!((g, a), (0, 255));
        assert_eq!(sample(300), [0, 0, 255, 255]);
        assert!(scene.transition.is_none());
    }
    assert_eq!(
        engine.get_studio_mode().selected_slide_id.as_deref(),
        Some("a")
    );
    assert_eq!(
        engine.get_project().slide("b").unwrap().transition.kind,
        TransitionKind::Cut
    );
    let cut = engine.transition_to_program_with_options(Some(0), None, None, true);
    assert_eq!(cut.selected_slide_id.as_deref(), Some("b"));
    assert_eq!(cut.program_slide_id, "a");
    engine.select_slide("a").unwrap();
    assert!(engine
        .transition_to_program_with_options(Some(0), None, None, true)
        .selected_slide_id
        .is_none());
}

#[test]
fn swap_respects_live_selection_and_committed_program() {
    for action in ["complete", "delete", "select", "take", "exit", "replace"] {
        let engine = studio_pair();
        take_fade(&engine);
        let expected = match action {
            "delete" => {
                engine.delete_slide("a").unwrap();
                "b"
            }
            "select" => {
                engine.select_slide("c").unwrap();
                "c"
            }
            "take" => {
                engine.transition_to_program_with_options(Some(0), None, None, true);
                "b"
            }
            "exit" => {
                engine.set_studio_mode(false);
                "b"
            }
            "replace" => {
                let mut project = engine.get_project();
                project.slides.rotate_right(1);
                engine.replace_project(project).unwrap();
                "c"
            }
            _ => "a",
        };
        if let Some(t) = &mut lock(&engine.scene).program_transition {
            t.started -= std::time::Duration::from_secs(1);
        }
        assert_eq!(
            engine.get_studio_mode().selected_slide_id.as_deref(),
            Some(expected),
            "{action}"
        );
    }
}
