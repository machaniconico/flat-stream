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
