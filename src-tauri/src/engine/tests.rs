use super::*;
use flat_core::{BusRouting, CanvasSpec, Easing};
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
fn preset_switch_and_project_round_trip() {
    let engine = StudioEngine::new();
    assert_eq!(
        engine.get_project(),
        Project::from_preset(PresetKind::GameStream)
    );
    let talk = engine.apply_preset(PresetKind::TalkCamera).unwrap();
    assert_eq!(talk, Project::from_preset(PresetKind::TalkCamera));
    let json = engine.export_project_json().unwrap();
    engine.apply_preset(PresetKind::TechPresentation).unwrap();
    assert_eq!(engine.import_project_json(&json).unwrap(), talk);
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
