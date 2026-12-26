use flat_core::TransitionKind::*;
use flat_render::{composite_transition, Frame};

#[test]
fn directions_move_the_incoming_scene_and_only_slides_push() {
    let mut a = Frame::new(2, 2);
    let mut b = a.clone();
    for i in 0..4 {
        a.set_pixel(i % 2, i / 2, [i as u8, 0, 0, 255]);
        b.set_pixel(i % 2, i / 2, [10 + i as u8, 0, 0, 255]);
    }
    for (kind, expected) in [
        (SwipeLeft, [11, 1, 13, 3]),
        (SwipeRight, [0, 10, 2, 12]),
        (SwipeUp, [12, 13, 2, 3]),
        (SwipeDown, [0, 1, 10, 11]),
        (SlideLeft, [11, 0, 13, 2]),
        (SlideRight, [1, 10, 3, 12]),
        (SlideUp, [12, 13, 0, 1]),
        (SlideDown, [2, 3, 10, 11]),
    ] {
        let frame = composite_transition(&a, &b, 0.5, kind, [0; 3]);
        assert_eq!(
            frame.data.iter().step_by(4).copied().collect::<Vec<_>>(),
            expected
        );
    }
}

#[test]
fn fades_cut_and_boundaries() {
    let a = Frame::filled(2, 3, [0; 4]);
    let b = Frame::filled(3, 2, [200; 4]);
    let mix = |kind, t| composite_transition(&a, &b, t, kind, [100, 50, 0]);
    assert_eq!(mix(Cut, 0.), b);
    assert_eq!(mix(Fade, 0.5).pixel(0, 0), Some([100; 4]));
    assert_eq!(mix(FadeToColor, 0.25).pixel(0, 0), Some([50, 25, 0, 128]));
    assert_eq!(mix(FadeToColor, 0.5).pixel(0, 0), Some([100, 50, 0, 255]));
    assert_eq!(
        mix(FadeToColor, 0.75).pixel(0, 0),
        Some([150, 125, 100, 228])
    );
    for kind in [MagicMove, Fade, FadeToColor, SlideDown, SwipeRight] {
        for t in [f32::NAN, -1., 0.] {
            assert_eq!(mix(kind, t), a);
        }
        assert!(mix(kind, 0.7).is_valid());
        for t in [1., 2., f32::INFINITY] {
            assert_eq!(mix(kind, t), b);
        }
    }
}

fn parity_fixture() -> serde_json::Value {
    serde_json::from_str(include_str!(
        "../../../src/test/fixtures/transition-parity.json"
    ))
    .unwrap()
}

#[test]
fn coordinate_samples_match_canvas_fixture() {
    let fixture = parity_fixture();
    let w = fixture["width"].as_u64().unwrap() as u32;
    let h = fixture["height"].as_u64().unwrap() as u32;
    let mut a = Frame::new(w, h);
    let mut b = a.clone();
    for y in 0..h {
        for x in 0..w {
            let (r, g) = (3 * x as u8, 4 * y as u8);
            a.set_pixel(x, y, [r, g, 0, 255]);
            b.set_pixel(x, y, [192 - r, 192 - g, 200, 255]);
        }
    }
    let samples = fixture["samples"].as_object().unwrap();
    assert_eq!(samples.len(), 15);
    for (name, points) in samples {
        let kind = serde_json::from_value(name.clone().into()).unwrap();
        for (index, t) in fixture["progress"].as_array().unwrap().iter().enumerate() {
            let p = t.as_f64().unwrap() as f32;
            let frame = composite_transition(&a, &b, p, kind, [0; 3]);
            for point in points.as_array().unwrap() {
                let x = point[0].as_u64().unwrap() as u32;
                let y = point[1].as_u64().unwrap() as u32;
                let [r, g, b]: [u8; 3] = serde_json::from_value(point[index + 2].clone()).unwrap();
                assert_eq!(
                    frame.pixel(x, y),
                    Some([r, g, b, 255]),
                    "{kind:?} {p} at {x},{y}"
                );
            }
        }
    }
}

#[test]
fn effects_handle_invalid_frames_spring_and_degenerate_axes() {
    use flat_core::{Easing, MagicMoveTransition};
    let invalid = [
        Frame::new(0, 1),
        Frame::new(1, 0),
        Frame::new(7681, 1),
        Frame {
            width: 1,
            height: 2,
            data: vec![0; 7],
        },
        Frame {
            width: u32::MAX,
            height: u32::MAX,
            data: vec![],
        },
    ];
    for name in parity_fixture()["samples"].as_object().unwrap().keys() {
        let kind = serde_json::from_value(name.clone().into()).unwrap();
        let mut timing = MagicMoveTransition {
            kind,
            ..MagicMoveTransition::new(1000, Easing::Spring)
        };
        let spring = timing.progress(250);
        assert_eq!(spring, 1.0);
        assert!(timing.progress(800) < 1.0);
        timing.duration_ms = 0;
        assert!(timing.is_instant());
        for (w, h) in [(1, 1), (1, 17), (23, 1), (13, 7)] {
            let a = Frame::filled(w, h, [255, 0, 0, 255]);
            let mut b = Frame::filled(5, 11, [0, 0, 255, 255]);
            b.set_pixel(2, 5, [0, 255, 0, 255]);
            let mix = |p| composite_transition(&a, &b, p, kind, [0; 3]);
            for t in [f32::NAN, f32::NEG_INFINITY, -0.1, 0.0] {
                assert_eq!(mix(t), a);
            }
            for t in [1.0, 1.1, f32::INFINITY, spring, timing.progress(0)] {
                assert_eq!(mix(t), b);
            }
            for t in [0.25, 0.5, 0.75] {
                let frame = mix(t);
                assert!(frame.is_valid());
                assert_eq!((frame.width, frame.height), (w, h));
                assert_eq!(
                    frame,
                    composite_transition(&a, &b.cover_resize(w, h), t, kind, [0; 3])
                );
            }
            for bad in &invalid {
                assert_eq!(composite_transition(bad, &b, 0.0, kind, [0; 3]), b);
                assert_eq!(composite_transition(&a, bad, 1.0, kind, [0; 3]), a);
                assert_eq!(
                    composite_transition(bad, &invalid[0], 0.5, kind, [0; 3]),
                    invalid[0]
                );
            }
        }
    }
}

#[test]
fn premultiplied_mix_and_center_boundaries() {
    let a = Frame::filled(1, 1, [255, 0, 0, 255]);
    let b = Frame::filled(1, 1, [0, 0, 255, 255]);
    assert_eq!(
        composite_transition(&a, &b, 0.5, Flash, [0; 3]).pixel(0, 0),
        Some([166, 77, 166, 255])
    );
    for kind in [
        ClockWipe,
        IrisOpen,
        DiamondWipe,
        BarnDoorOpen,
        DiagonalWipe,
        BlindsHorizontal,
        BlindsVertical,
        Glitch,
    ] {
        assert_eq!(composite_transition(&a, &b, 0.5, kind, [0; 3]), b);
    }
    for kind in [IrisClose, BarnDoorClose] {
        assert_eq!(composite_transition(&a, &b, 0.5, kind, [0; 3]), a);
    }
    let b = Frame::filled(1, 1, [0, 0, 255, 85]);
    for kind in [ZoomIn, ZoomOut, CrossZoom, Pixelate] {
        assert_eq!(
            composite_transition(&a, &b, 0.5, kind, [0; 3]).pixel(0, 0),
            Some([191, 0, 64, 170])
        );
    }
}
