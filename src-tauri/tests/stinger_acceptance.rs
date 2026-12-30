use std::{fs, path::Path};

use flat_core::{Easing, MagicMoveTransition, Project, Slide, StingerConfig, TransitionKind};
use flat_render::{composite_stinger_transition, composite_transition, Frame};
use flat_studio::engine::{StingerTestClock, StudioEngine};
use image::{Rgba, RgbaImage};
use serde_json::{json, Value};

type Pixel = [u8; 4];
const RED: Pixel = [255, 0, 0, 255];
const BLUE: Pixel = [0, 0, 255, 255];
const GREEN: Pixel = [0, 255, 0, 255];
const YELLOW: Pixel = [255, 255, 0, 255];
const MAGENTA: Pixel = [255, 0, 255, 255];
const CLEAR_GREEN: Pixel = [0, 255, 0, 0];
const HALF_GREEN: Pixel = [0, 255, 0, 128];
const OVER_RED: Pixel = [127, 128, 0, 255];
const OVER_BLUE: Pixel = [0, 128, 127, 255];

// Lossless 64×64 fixtures: clear/half-green halves and opaque yellow.
const ALPHA_WEBP: &[u8] = &[
    82, 73, 70, 70, 38, 0, 0, 0, 87, 69, 66, 80, 86, 80, 56, 76, 25, 0, 0, 0, 47, 63, 192, 15, 16,
    15, 48, 255, 17, 3, 24, 12, 177, 96, 50, 127, 233, 24, 250, 34, 250, 31, 80, 245, 29, 0,
];
const YELLOW_WEBP: &[u8] = &[
    82, 73, 70, 70, 34, 0, 0, 0, 87, 69, 66, 80, 86, 80, 56, 76, 22, 0, 0, 0, 47, 63, 192, 15, 0,
    7, 208, 255, 254, 71, 255, 3, 64, 66, 248, 255, 94, 139, 232, 127, 234, 7,
];

fn project_json(transition: Value) -> Value {
    json!({ "slides": [{ "id": "b", "name": "B", "transition": transition }] })
}

fn saved_json(project: &Project) -> Value {
    let exported: Value = serde_json::from_str(&project.to_json().unwrap()).unwrap();
    exported["slides"][0]["transition"].clone()
}

fn explicit_config() -> Value {
    json!({"path":"clip.webp","cut_point_ms":123,"audio_enabled":true,"audio_volume":0.75})
}

fn stinger(duration_ms: u64, cut_point_ms: u64, path: &str) -> MagicMoveTransition {
    let config: flat_core::model::StingerConfig = StingerConfig {
        path: path.into(),
        cut_point_ms,
        audio_enabled: false,
        audio_volume: 1.0,
    };
    MagicMoveTransition {
        kind: TransitionKind::Stinger,
        duration_ms,
        easing: Easing::Spring,
        stinger: Some(config),
        ..MagicMoveTransition::default()
    }
}

fn speaking_stinger(path: &Path, duration_ms: u64, gain: f32) -> MagicMoveTransition {
    let mut timing = stinger(duration_ms, 300, path.to_str().unwrap());
    let config = timing.stinger.as_mut().unwrap();
    config.audio_enabled = true;
    config.audio_volume = gain;
    timing
}

fn picture(id: &str, color: &str, transition: MagicMoveTransition) -> Slide {
    let mut slide = Slide::new(id, id).with_transition(transition);
    slide.background = color.into();
    slide
}

fn studio_fixture(b: MagicMoveTransition) -> (StudioEngine, StingerTestClock) {
    let (engine, clock) = StudioEngine::new_with_stinger_test_clock();
    clock.set_ms(0);
    for source in engine.get_project().audio_sources {
        engine.remove_audio_source(&source.id).unwrap();
    }
    let mut dual = engine.get_project().dual_canvas;
    (dual.landscape.width, dual.landscape.height) = (320, 180);
    (dual.portrait.width, dual.portrait.height) = (180, 320);
    engine.update_dual_canvas(dual);
    let instant = MagicMoveTransition {
        kind: TransitionKind::Cut,
        ..MagicMoveTransition::default()
    };
    engine
        .replace_slides(
            vec![
                picture("a", "#ff0000", instant),
                picture("b", "#0000ff", b),
                picture("c", "#ff00ff", stinger(1000, 500, "")),
            ],
            "a",
        )
        .unwrap();
    (engine, clock)
}

fn saved_b(engine: &StudioEngine) -> MagicMoveTransition {
    engine
        .get_project()
        .slides
        .into_iter()
        .find(|slide| slide.id == "b")
        .unwrap()
        .transition
}

fn monitor(engine: &StudioEngine, program: bool, vertical: bool) -> ([Pixel; 2], bool) {
    let packet = engine.render_monitor_raw(vertical, program).unwrap();
    assert_eq!(&packet[..4], b"FSPR");
    let header_len = u16::from_le_bytes(packet[6..8].try_into().unwrap()) as usize;
    let width = u32::from_le_bytes(packet[8..12].try_into().unwrap()) as usize;
    let height = u32::from_le_bytes(packet[12..16].try_into().unwrap()) as usize;
    assert_eq!(
        (width, height),
        if vertical { (180, 320) } else { (320, 180) }
    );
    assert_eq!(packet.len(), header_len + width * height * 4);
    let sample = |x| {
        let offset = header_len + 4 * ((height / 2) * width + x);
        packet[offset..offset + 4].try_into().unwrap()
    };
    (
        [sample(width / 4), sample(3 * width / 4)],
        packet[5] & 1 != 0,
    )
}

fn assert_monitor(engine: &StudioEngine, program: bool, color: Pixel, active: bool) {
    assert_eq!(monitor(engine, program, false), ([color; 2], active));
}

fn prepare_preview(engine: &StudioEngine, clock: &StingerTestClock, elapsed_ms: u64) {
    clock.set_ms(elapsed_ms);
    monitor(engine, false, false);
    clock.drain_assets(engine);
}

fn png(path: &Path, left: Pixel, right: Pixel) {
    RgbaImage::from_fn(64, 64, |x, _| Rgba(if x < 32 { left } else { right }))
        .save_with_format(path, image::ImageFormat::Png)
        .unwrap();
}

fn wav(path: &Path, rate: u32) {
    // RIFF/WAVE, mono PCM16, four frames of 4096/32768.
    let mut bytes = b"RIFF".to_vec();
    bytes.extend(44u32.to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16u32.to_le_bytes());
    bytes.extend(1u16.to_le_bytes());
    bytes.extend(1u16.to_le_bytes());
    bytes.extend(rate.to_le_bytes());
    bytes.extend((2 * rate).to_le_bytes());
    bytes.extend(2u16.to_le_bytes());
    bytes.extend(16u16.to_le_bytes());
    bytes.extend(b"data");
    bytes.extend(8u32.to_le_bytes());
    for _ in 0..4 {
        bytes.extend(4096i16.to_le_bytes());
    }
    fs::write(path, bytes).unwrap();
}

fn assert_mix(
    engine: &StudioEngine,
    frames: usize,
    voiced_frames: usize,
    gain: f32,
    tolerance: f32,
) {
    let (buses, _) = engine.mix_probe(frames, 0).unwrap();
    for (name, samples) in [
        ("monitor", buses.monitor),
        ("stream", buses.stream),
        ("record", buses.record),
    ] {
        assert_eq!(samples.len(), 2 * frames, "{name}");
        for (index, sample) in samples.iter().enumerate() {
            let expected = if index / 2 < voiced_frames {
                0.125 * gain
            } else {
                0.0
            };
            assert!(
                (sample - expected).abs() <= tolerance,
                "{name}[{index}]: {sample} != {expected}"
            );
        }
    }
}

fn silence(engine: &StudioEngine) {
    assert_mix(engine, 8, 0, 0.0, 0.0);
}

#[test]
fn stinger_round_trips_and_omits_absent_config() {
    let legacy = Project::from_json(&project_json(json!({})).to_string()).unwrap();
    let exported = saved_json(&legacy);
    assert_eq!(exported["duration_ms"], 450);
    assert_eq!(exported["easing"], "ease_in_out");
    assert!(exported.get("kind").is_none());
    assert!(exported.get("stinger").is_none());

    for timing in [
        json!({"kind":"stinger","duration_ms":450}),
        json!({"kind":"stinger","duration_ms":450,"stinger":null}),
    ] {
        let project = Project::from_json(&project_json(timing).to_string()).unwrap();
        assert_eq!(project.slides[0].transition.kind, TransitionKind::Stinger);
        assert!(project.slides[0].transition.stinger.is_none());
        let exported = saved_json(&project);
        assert_eq!(exported["kind"], "stinger");
        assert_eq!(exported["duration_ms"], 450);
        assert!(exported.get("stinger").is_none());
    }

    let explicit = json!({"kind":"stinger","duration_ms":450,"easing":"ease_in_out","stinger":explicit_config()});
    let project = Project::from_json(&project_json(explicit.clone()).to_string()).unwrap();
    assert_eq!(saved_json(&project), explicit);
    assert_eq!(
        Project::from_json(&project.to_json().unwrap()).unwrap(),
        project
    );

    for cut in [json!("123"), json!(-1), json!(1.5)] {
        let mut invalid = explicit.clone();
        invalid["stinger"]["cut_point_ms"] = cut;
        assert!(Project::from_json(&project_json(invalid).to_string()).is_err());
    }
    for key in ["path", "cut_point_ms", "audio_enabled", "audio_volume"] {
        let mut invalid = explicit.clone();
        invalid["stinger"].as_object_mut().unwrap().remove(key);
        assert!(
            Project::from_json(&project_json(invalid).to_string()).is_err(),
            "{key}"
        );
    }
    assert!(Project::from_json(&project_json(json!({"kind":"unknown"})).to_string()).is_err());
}

#[test]
fn stinger_sanitizes_project_and_direct_transition_edit() {
    let prefix = "x".repeat(4095);
    let path = format!("\u{0085}  {prefix}😀尾  \u{0085}");
    let mut project: Project = serde_json::from_value(project_json(json!({
        "kind":"stinger","duration_ms":90_000,
        "stinger":{"path":path,"cut_point_ms":u64::MAX,"audio_enabled":true,"audio_volume":3}
    })))
    .unwrap();
    project.sanitize();
    let timing = &project.slides[0].transition;
    assert_eq!(timing.duration_ms, 60_000);
    assert_eq!(
        timing.stinger.as_ref().unwrap(),
        &StingerConfig {
            path: format!("{prefix}😀"),
            cut_point_ms: 60_000,
            audio_enabled: true,
            audio_volume: 2.0,
        }
    );
    let normalized = project.clone();
    project.sanitize();
    assert_eq!(project, normalized);

    let (engine, _) = studio_fixture(stinger(1000, 500, ""));
    for (volume, expected) in [
        (f32::NAN, 0.0),
        (f32::INFINITY, 0.0),
        (f32::NEG_INFINITY, 0.0),
        (-0.25, 0.0),
        (0.0, 0.0),
        (1.0, 1.0),
    ] {
        let mut edit = stinger(0, 300, " \u{0085}\t ");
        edit.stinger.as_mut().unwrap().audio_volume = volume;
        engine.update_transition("b", edit).unwrap();
        let saved = saved_b(&engine);
        assert_eq!(saved.duration_ms, 0);
        assert_eq!(
            saved.stinger.unwrap(),
            StingerConfig {
                path: String::new(),
                cut_point_ms: 0,
                audio_enabled: false,
                audio_volume: expected,
            }
        );
    }

    let mut dormant = stinger(400, 700, " \u{0085}Folder/My Clip.WebP\u{0085}");
    dormant.kind = TransitionKind::Fade;
    engine.update_transition("b", dormant).unwrap();
    let saved = saved_b(&engine);
    assert_eq!(saved.kind, TransitionKind::Fade);
    assert_eq!(
        saved.stinger.unwrap(),
        StingerConfig {
            path: "Folder/My Clip.WebP".into(),
            cut_point_ms: 400,
            audio_enabled: false,
            audio_volume: 1.0,
        }
    );
}

#[test]
fn stinger_composites_transparent_and_partial_alpha_at_the_exact_cut() {
    let a = Frame::filled(2, 1, RED);
    let b = Frame::filled(2, 1, BLUE);
    let mut overlay = Frame::filled(2, 1, CLEAR_GREEN);
    overlay.set_pixel(1, 0, HALF_GREEN);
    for (progress, base, blended) in [
        (0.0, RED, OVER_RED),
        (0.299, RED, OVER_RED),
        (0.300, BLUE, OVER_BLUE),
        (0.301, BLUE, OVER_BLUE),
    ] {
        let frame = composite_stinger_transition(&a, &b, progress, 1000, 300, Some(&overlay));
        assert_eq!(frame.pixel(0, 0), Some(base), "progress {progress}");
        assert_eq!(frame.pixel(1, 0), Some(blended), "progress {progress}");
    }
    assert_eq!(
        composite_stinger_transition(&a, &b, 1.0, 1000, 300, Some(&overlay)),
        b
    );
}

#[test]
fn stinger_handles_zero_end_and_nonfinite_progress() {
    let a = Frame::filled(2, 1, RED);
    let b = Frame::filled(2, 1, BLUE);
    let mut overlay = Frame::filled(2, 1, GREEN);
    overlay.set_pixel(0, 0, CLEAR_GREEN);
    let paint =
        |p, duration, cut| composite_stinger_transition(&a, &b, p, duration, cut, Some(&overlay));
    let mut incoming_covered = b.clone();
    incoming_covered.set_pixel(1, 0, GREEN);
    let mut outgoing_covered = a.clone();
    outgoing_covered.set_pixel(1, 0, GREEN);
    assert_eq!(paint(0.0, 1000, 0), incoming_covered);
    for p in [-0.1, f64::NEG_INFINITY, f64::NAN] {
        assert_eq!(paint(p, 1000, 0), a);
    }
    for cut in [1000, 1500] {
        assert_eq!(paint(0.999, 1000, cut), outgoing_covered);
        for p in [1.0, 1.1, f64::INFINITY] {
            assert_eq!(paint(p, 1000, cut), b);
        }
    }
    assert_eq!(paint(f64::NAN, 0, 1500), b);
    for (p, expected) in [(0.49, a.clone()), (0.5, b.clone())] {
        assert_eq!(
            composite_transition(&a, &b, p, TransitionKind::Stinger, [0; 3]),
            expected
        );
    }
}

#[test]
fn stinger_center_covers_mismatched_frames_and_skips_invalid_overlay() {
    let a = Frame::filled(2, 2, RED);
    let mut b = Frame::new(4, 2);
    let mut overlay = Frame::filled(4, 2, CLEAR_GREEN);
    let mut cropped = Frame::new(2, 2);
    for y in 0..2 {
        for x in 0..4 {
            let color = [20 * x as u8, 40 * y as u8, 255, 255];
            b.set_pixel(x, y, color);
            if (1..=2).contains(&x) {
                cropped.set_pixel(x - 1, y, color);
            } else {
                overlay.set_pixel(x, y, GREEN);
            }
        }
    }
    let paint = |from, to, p, top| composite_stinger_transition(from, to, p, 1000, 500, top);
    assert_eq!(paint(&a, &b, 0.5, Some(&overlay)), cropped);
    assert_eq!(paint(&a, &b, 1.0, Some(&overlay)), b);
    let broken = Frame {
        width: 2,
        height: 2,
        data: vec![255; 15],
    };
    assert_eq!(paint(&a, &b, 0.5, Some(&broken)), cropped);
    assert_eq!(paint(&broken, &b, 0.4, Some(&overlay)), b);
    assert_eq!(paint(&a, &broken, 0.6, Some(&overlay)), a);
    let broken_incoming = Frame {
        width: 4,
        height: 2,
        data: vec![255; 3],
    };
    assert_eq!(
        paint(&broken, &broken_incoming, 0.5, Some(&overlay)),
        broken_incoming
    );
}

#[test]
fn stinger_engine_loads_alpha_png_and_webp_on_preview_and_program() {
    let temp = tempfile::tempdir().unwrap();
    let png_path = temp.path().join("overlay.PNG");
    let webp_path = temp.path().join("overlay.webp");
    png(&png_path, CLEAR_GREEN, HALF_GREEN);
    fs::write(&webp_path, ALPHA_WEBP).unwrap();
    for path in [png_path, webp_path] {
        for (duration, cut) in [(1000, 300), (300, 35)] {
            let (engine, clock) = studio_fixture(stinger(duration, cut, path.to_str().unwrap()));
            engine.set_studio_mode(true);
            engine.select_slide("b").unwrap();
            assert!(engine.transition_to_program(None, None).transitioning);
            clock.drain_assets(&engine);
            for (ms, expected, active) in [
                (cut - 1, [RED, OVER_RED], true),
                (cut, [BLUE, OVER_BLUE], true),
                (duration, [BLUE, BLUE], false),
            ] {
                clock.set_ms(ms);
                for program in [false, true] {
                    for vertical in [false, true] {
                        assert_eq!(
                            monitor(&engine, program, vertical),
                            (expected, active),
                            "{} at {ms}ms, program={program}, vertical={vertical}",
                            path.display()
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn stinger_engine_plays_numbered_frames_by_numeric_suffix() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    png(&root.join("frame_2.png"), GREEN, GREEN);
    fs::write(root.join("frame_10.webp"), YELLOW_WEBP).unwrap();
    png(&root.join("frame_20.png"), MAGENTA, MAGENTA);
    png(&root.join("cover.png"), RED, RED);
    fs::create_dir(root.join("nested")).unwrap();
    png(&root.join("nested/0.png"), RED, RED);

    let (engine, clock) = studio_fixture(stinger(900, 450, root.to_str().unwrap()));
    engine.select_slide("b").unwrap();
    for (ms, color) in [
        (0, GREEN),
        (299, GREEN),
        (300, YELLOW),
        (599, YELLOW),
        (600, MAGENTA),
        (899, MAGENTA),
    ] {
        prepare_preview(&engine, &clock, ms);
        assert_monitor(&engine, false, color, true);
    }
    clock.set_ms(900);
    assert_monitor(&engine, false, BLUE, false);

    let ties = root.join("ties");
    fs::create_dir(&ties).unwrap();
    png(&ties.join("01.PNG"), GREEN, GREEN);
    png(&ties.join("1.png"), MAGENTA, MAGENTA);
    fs::write(ties.join("1.webp"), YELLOW_WEBP).unwrap();
    png(&ties.join("take99_3.png"), GREEN, GREEN);
    png(&ties.join("take_10.png"), MAGENTA, MAGENTA);
    png(&ties.join("18446744073709551615.png"), YELLOW, YELLOW);
    png(&ties.join("overflow_18446744073709551616.png"), RED, RED);
    png(&ties.join("non_ascii_٢.png"), RED, RED);

    let (engine, clock) = studio_fixture(stinger(1800, 900, ties.to_str().unwrap()));
    engine.select_slide("b").unwrap();
    for (i, color) in [GREEN, MAGENTA, YELLOW, GREEN, MAGENTA, YELLOW]
        .into_iter()
        .enumerate()
    {
        let start = i as u64 * 300;
        for ms in [start, start + 299] {
            prepare_preview(&engine, &clock, ms);
            assert_monitor(&engine, false, color, true);
        }
    }
}

#[test]
fn stinger_engine_falls_back_on_unavailable_and_corrupt_assets() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for name in ["empty", "no-frames", "oversized", "sequence"] {
        fs::create_dir(root.join(name)).unwrap();
    }
    fs::write(root.join("bad.png"), b"corrupt").unwrap();
    png(&root.join("unsupported.jpg"), GREEN, GREEN);
    png(&root.join("pending.png"), GREEN, GREEN);
    png(&root.join("no-frames/cover.png"), GREEN, GREEN);
    png(&root.join("oversized/0.png"), GREEN, GREEN);
    for i in 0..4096 {
        fs::write(root.join(format!("oversized/{i}.txt")), []).unwrap();
    }

    for path in [
        "",
        "missing.webp",
        "bad.png",
        "unsupported.jpg",
        "empty",
        "no-frames",
        "oversized",
        "pending.png",
    ] {
        let absolute = root.join(path);
        let asset = if path.is_empty() {
            ""
        } else {
            absolute.to_str().unwrap()
        };
        let (engine, clock) = studio_fixture(stinger(1000, 300, asset));
        engine.select_slide("b").unwrap();
        if path != "pending.png" {
            clock.drain_assets(&engine);
        }
        for (ms, color, active) in [(299, RED, true), (300, BLUE, true), (1000, BLUE, false)] {
            clock.set_ms(ms);
            assert_eq!(
                monitor(&engine, false, false),
                ([color; 2], active),
                "{path} at {ms}ms"
            );
        }
        clock.drain_assets(&engine);
        assert_monitor(&engine, false, BLUE, false);
    }

    png(&root.join("sequence/1.png"), GREEN, GREEN);
    fs::write(root.join("sequence/2.png"), b"corrupt").unwrap();
    png(&root.join("sequence/3.png"), MAGENTA, MAGENTA);
    let sequence = root.join("sequence");
    let (engine, clock) = studio_fixture(stinger(900, 450, sequence.to_str().unwrap()));
    engine.select_slide("b").unwrap();
    for (ms, color) in [
        (299, GREEN),
        (300, RED),
        (450, BLUE),
        (599, BLUE),
        (600, MAGENTA),
    ] {
        prepare_preview(&engine, &clock, ms);
        assert_monitor(&engine, false, color, true);
    }

    let kind_only = MagicMoveTransition {
        stinger: None,
        ..stinger(900, 0, "")
    };
    let (engine, clock) = studio_fixture(kind_only);
    engine.select_slide("b").unwrap();
    for (ms, color) in [(449, RED), (450, BLUE)] {
        clock.set_ms(ms);
        assert_monitor(&engine, false, color, true);
    }

    let broken = root.join("repaired.png");
    let replacement = root.join("replacement.png");
    fs::write(&broken, b"corrupt").unwrap();
    png(&replacement, MAGENTA, MAGENTA);
    let timing = stinger(1000, 300, broken.to_str().unwrap());
    let (engine, clock) = studio_fixture(timing.clone());
    engine.select_slide("b").unwrap();
    prepare_preview(&engine, &clock, 299);
    assert_monitor(&engine, false, RED, true);
    png(&broken, GREEN, GREEN);
    prepare_preview(&engine, &clock, 300);
    assert_monitor(&engine, false, BLUE, true);

    clock.set_ms(1000);
    engine.select_slide("a").unwrap();
    engine.select_slide("b").unwrap();
    prepare_preview(&engine, &clock, 1299);
    assert_monitor(&engine, false, GREEN, true);

    let mut edit = timing;
    edit.stinger.as_mut().unwrap().path = replacement.to_str().unwrap().into();
    engine.update_transition("b", edit).unwrap();
    assert_monitor(&engine, false, RED, true);
    prepare_preview(&engine, &clock, 1300);
    assert_monitor(&engine, false, MAGENTA, true);
}

#[test]
fn stinger_program_take_snapshots_timing_and_completes_swap_on_duration() {
    let (engine, clock) = studio_fixture(stinger(1000, 700, ""));
    engine.set_studio_mode(true);
    engine.select_slide("b").unwrap();
    let take = engine.transition_to_program_with_options(
        Some(600),
        None,
        Some(TransitionKind::Stinger),
        true,
    );
    assert_eq!(take.program_slide_id, "b");
    assert!(take.transitioning);
    let initial = take.program_slide.unwrap().transition;
    assert_eq!(initial.duration_ms, 1000);
    assert_eq!(initial.stinger.unwrap().cut_point_ms, 700);

    engine
        .update_transition("b", stinger(1000, 100, ""))
        .unwrap();
    for ms in [500, 599] {
        clock.set_ms(ms);
        assert_monitor(&engine, false, BLUE, true);
        assert_monitor(&engine, true, RED, true);
        let status = engine.get_studio_mode();
        assert_eq!(status.selected_slide_id.as_deref(), Some("b"));
        assert_eq!(status.program_slide_id, "b");
        assert!(status.transitioning);
    }
    clock.set_ms(600);
    assert_monitor(&engine, true, BLUE, false);
    let status = engine.get_studio_mode();
    assert!(!status.transitioning);
    assert_eq!(status.selected_slide_id.as_deref(), Some("a"));
    assert_eq!(status.program_slide_id, "b");
    let saved = saved_b(&engine);
    assert_eq!(saved.duration_ms, 1000);
    assert_eq!(saved.stinger.unwrap().cut_point_ms, 100);
}

#[test]
fn stinger_retake_keeps_visible_base_and_drops_superseded_asset_work() {
    let temp = tempfile::tempdir().unwrap();
    let overlay = temp.path().join("bumper.png");
    png(&overlay, GREEN, GREEN);
    let mut timing = speaking_stinger(&overlay, 1000, 1.0);
    timing.stinger.as_mut().unwrap().cut_point_ms = 700;

    for (retake_at, expected_base, ready) in [(200, RED, false), (800, BLUE, true)] {
        let mut timing = timing.clone();
        if ready {
            timing.stinger.as_mut().unwrap().audio_enabled = false;
        }
        let (engine, clock) = studio_fixture(timing);
        wav(
            &overlay.with_extension("wav"),
            engine.get_project().output.audio_sample_rate,
        );
        engine.set_studio_mode(true);
        engine.select_slide("b").unwrap();
        engine.transition_to_program(None, None);
        if ready {
            clock.drain_assets(&engine);
            clock.set_ms(retake_at);
            assert_monitor(&engine, true, GREEN, true);
        } else {
            clock.set_ms(retake_at);
            assert_monitor(&engine, true, RED, true);
        }

        engine.select_slide("c").unwrap();
        assert_eq!(
            engine.transition_to_program(None, None).program_slide_id,
            "c"
        );
        clock.drain_assets(&engine);
        for program in [false, true] {
            assert_monitor(&engine, program, expected_base, true);
        }
        silence(&engine);
        clock.set_ms(retake_at + 499);
        assert_monitor(&engine, true, expected_base, true);
        clock.set_ms(retake_at + 500);
        assert_monitor(&engine, true, MAGENTA, true);
        silence(&engine);
    }
}

#[test]
fn stinger_audio_queues_once_at_take_start_with_linear_gain() {
    let temp = tempfile::tempdir().unwrap();
    let overlay = temp.path().join("bumper.png");
    png(&overlay, CLEAR_GREEN, HALF_GREEN);
    let (engine, clock) = studio_fixture(speaking_stinger(&overlay, 1000, 2.0));
    wav(
        &overlay.with_extension("wav"),
        engine.get_project().output.audio_sample_rate,
    );
    engine.set_studio_mode(true);
    engine.select_slide("b").unwrap();
    clock.drain_assets(&engine);
    monitor(&engine, false, false);
    silence(&engine);

    // Replay through the same two selections as the slide toolbar.
    engine.select_slide("a").unwrap();
    engine.select_slide("b").unwrap();
    clock.drain_assets(&engine);
    monitor(&engine, false, false);
    silence(&engine);

    for start in [0, 1100] {
        clock.set_ms(start);
        assert!(engine.transition_to_program(None, None).transitioning);
        let original = saved_b(&engine);
        if start == 0 {
            let mut edited = original.clone();
            edited.stinger.as_mut().unwrap().audio_volume = 0.0;
            engine.update_transition("b", edited).unwrap();
        }
        clock.drain_assets(&engine);
        assert_mix(&engine, 1, 1, 2.0, 1e-6);
        for _ in 0..3 {
            assert!(engine.get_studio_mode().transitioning);
            for program in [false, true] {
                for vertical in [false, true] {
                    let (pixels, active) = monitor(&engine, program, vertical);
                    assert!(active, "the cue starts before completion");
                    if start == 0 {
                        assert_eq!(pixels, [RED, OVER_RED]);
                    }
                }
            }
        }
        clock.set_ms(start + 1000);
        assert_monitor(&engine, true, BLUE, false);
        assert_mix(&engine, 8, 3, 2.0, 1e-6);
        silence(&engine);
        assert!(engine.get_project().soundboard.is_empty());

        if start == 0 {
            engine.update_transition("b", original).unwrap();
            engine.select_slide("a").unwrap();
            assert!(!engine.transition_to_program(Some(0), None).transitioning);
            engine.select_slide("b").unwrap();
        }
    }
}

#[test]
fn stinger_audio_supports_direct_wav_and_directory_sidecar() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("bumper");
    let wave = temp.path().join("bumper.wav");
    fs::create_dir(&dir).unwrap();
    png(&dir.join("1.png"), CLEAR_GREEN, HALF_GREEN);

    for (path, gain, tolerance, has_overlay) in [
        (&wave, 0.5, 1e-6, false),
        (&dir, 0.5, 1e-6, true),
        (&wave, 0.0001, 1e-8, false),
    ] {
        let (engine, clock) = studio_fixture(speaking_stinger(path, 1000, gain));
        wav(&wave, engine.get_project().output.audio_sample_rate);
        engine.select_slide("b").unwrap();
        for (ms, base, blended) in [(299, RED, OVER_RED), (300, BLUE, OVER_BLUE)] {
            prepare_preview(&engine, &clock, ms);
            let pixels = [base, if has_overlay { blended } else { base }];
            assert_eq!(monitor(&engine, false, false), (pixels, true));
        }
        assert_mix(&engine, 8, 4, gain, tolerance);
        silence(&engine);

        clock.set_ms(1000);
        engine.select_slide("a").unwrap();
        engine.select_slide("b").unwrap();
        clock.drain_assets(&engine);
        assert_mix(&engine, 8, 4, gain, tolerance);
        silence(&engine);
    }
}

#[test]
fn stinger_audio_is_silent_for_unplayable_disabled_muted_or_instant_cues() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let overlay = root.join("missing-sidecar.png");
    let corrupt = root.join("corrupt.wav");
    let valid = root.join("valid.wav");
    let no_wav = root.join("no-wav");
    let trailing_separator = format!("{}/", no_wav.display());
    png(&overlay, GREEN, GREEN);
    fs::write(&corrupt, b"RIFF invalid PCM16").unwrap();
    fs::create_dir(&no_wav).unwrap();

    for (path, enabled, gain, duration) in [
        (overlay.as_path(), true, 1.0, 1000),
        (&corrupt, true, 1.0, 1000),
        (&valid, false, 1.0, 1000),
        (&valid, true, 0.0, 1000),
        (&valid, true, 1.0, 0),
        (Path::new("."), true, 1.0, 1000),
        (Path::new("/"), true, 1.0, 1000),
        (Path::new(&trailing_separator), true, 1.0, 1000),
    ] {
        let mut timing = speaking_stinger(path, duration, gain);
        timing.stinger.as_mut().unwrap().audio_enabled = enabled;
        let (engine, clock) = studio_fixture(timing);
        wav(&valid, engine.get_project().output.audio_sample_rate);
        engine.select_slide("b").unwrap();
        clock.drain_assets(&engine);
        if duration == 0 {
            assert_monitor(&engine, false, BLUE, false);
        }
        silence(&engine);
    }

    let (engine, clock) = studio_fixture(speaking_stinger(&valid, 1000, 1.0));
    engine.set_studio_mode(true);
    engine.select_slide("b").unwrap();
    assert!(engine.transition_to_program(None, None).transitioning);
    clock.set_ms(1000);
    clock.drain_assets(&engine);
    silence(&engine);
    assert_monitor(&engine, true, BLUE, false);
}
