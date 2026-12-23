//! F2 (S7) 受け入れテスト: `flat_render::segment` の純関数とレンダラ統合(AC-10〜AC-34)。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use flat_core::*;
use flat_render::compositor::{plan_frame, CpuReason, FramePath, GpuLimits, WidgetSnapshot};
use flat_render::segment::*;
use flat_render::{Frame, RenderStyle, SoftwareRenderer};

// ---- モックセグメンター ----------------------------------------------------

type MatteFn = Box<dyn Fn(u32, u32, u32) -> u8 + Send + Sync>;

struct Mock {
    matte: MatteFn,
    fail: AtomicBool,
    panic: AtomicBool,
    inputs: Mutex<Vec<(u32, u32, Vec<u8>)>>,
}

impl Mock {
    fn new(matte: impl Fn(u32, u32, u32) -> u8 + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            matte: Box::new(matte),
            fail: AtomicBool::new(false),
            panic: AtomicBool::new(false),
            inputs: Mutex::new(Vec::new()),
        })
    }
    fn constant(value: u8) -> Arc<Self> {
        Self::new(move |_, _, _| value)
    }
}

impl Segmenter for Mock {
    fn name(&self) -> &str {
        "mock"
    }
    fn segment(&self, input: SegmentInput<'_>, matte: &mut [u8]) -> Result<(), SegmentError> {
        self.inputs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((input.width, input.height, input.rgba.to_vec()));
        if self.panic.load(Ordering::SeqCst) {
            panic!("mock segmenter panic");
        }
        if self.fail.load(Ordering::SeqCst) {
            return Err(SegmentError::Failed("mock failure".into()));
        }
        assert_eq!(matte.len(), (input.width * input.height) as usize);
        for (i, m) in matte.iter_mut().enumerate() {
            let i = i as u32;
            *m = (self.matte)(i % input.width, i / input.width, input.width);
        }
        Ok(())
    }
}

// ---- 描画ヘルパー ----------------------------------------------------------

fn style() -> RenderStyle {
    RenderStyle { drop_shadow: false, ..Default::default() }
}

fn renderer(mock: &Arc<Mock>) -> SoftwareRenderer {
    let segmenter: Arc<dyn Segmenter> = mock.clone();
    SoftwareRenderer::with_style(style()).with_segmenter(segmenter)
}

/// `patch` の値は JSON リテラル(このクレートは serde_json に依存しないため、JSON 文字列から読み込む)
fn removal(mode: &str, patch: &[(&str, &str)]) -> LayerFilter {
    let mut fields = [
        ("strength", "1.0"),
        ("edge_feather", "0.0"),
        ("temporal_smoothing", "0.0"),
        ("background_blur", "0.5"),
        ("background_color", "\"#00b140\""),
    ];
    for &(key, value) in patch {
        fields.iter_mut().find(|(k, _)| *k == key).expect("known field").1 = value;
    }
    let body: String = fields.iter().map(|(k, v)| format!(",\"{k}\":{v}")).collect();
    let mut slide = Slide::new("fixture", "fixture");
    slide.layers.push(Layer::new("fixture", "fixture", LayerKind::Screen { source_id: "x".into() }));
    slide.layers[0].filters = vec![LayerFilter {
        id: "bg".into(),
        enabled: true,
        kind: LayerFilterKind::Flip { horizontal: false, vertical: false },
    }];
    let mut project = Project::new("fixture");
    project.slides = vec![slide];
    let json = project.to_json().expect("fixture serializes");
    // 整形済み JSON の Flip フィルタを background_removal に差し替える
    let compact: String = json.chars().filter(|c| !c.is_whitespace()).collect();
    let start = compact.find("\"filters\":[").expect("filters key") + "\"filters\":[".len();
    let end = start + compact[start..].find(']').expect("filters end");
    let replaced = format!(
        "{}{{\"id\":\"bg\",\"kind\":{{\"type\":\"background_removal\",\"mode\":\"{mode}\"{body}}}}}{}",
        &compact[..start],
        &compact[end..]
    );
    let project = Project::from_json(&replaced).expect("background_removal filter must load");
    project.slides[0].layers[0].filters[0].clone()
}

fn flip_horizontal() -> LayerFilter {
    LayerFilter {
        id: "flip".into(),
        enabled: true,
        kind: LayerFilterKind::Flip { horizontal: true, vertical: false },
    }
}

fn layer(id: &str, source: &str, x: f32, y: f32, w: f32, h: f32, filters: Vec<LayerFilter>) -> Layer {
    let mut layer = Layer::new(id, id, LayerKind::Screen { source_id: source.into() })
        .with_transform(Transform { x, y, width: w, height: h, ..Transform::default() });
    layer.filters = filters;
    layer
}

fn slide(layers: Vec<Layer>) -> Slide {
    let mut slide = Slide::new("s", "Slide");
    slide.background = "#000000".into();
    slide.layers = layers;
    slide
}

fn frame_from(w: u32, h: u32, pixel: impl Fn(u32, u32) -> [u8; 4]) -> Frame {
    let mut frame = Frame::filled(w, h, [0, 0, 0, 255]);
    for y in 0..h {
        for x in 0..w {
            frame.set_pixel(x, y, pixel(x, y));
        }
    }
    frame
}

fn gradient(w: u32, h: u32) -> Frame {
    frame_from(w, h, |x, y| [(x * 30) as u8, (y * 30) as u8, 90, 255])
}

/// 8×8 の地に 4×4 の明るいブロック(AC-11 の入力)
fn block() -> Frame {
    frame_from(8, 8, |x, y| {
        if (2..6).contains(&x) && (2..6).contains(&y) {
            [200, 200, 200, 255]
        } else {
            [10, 20, 30, 255]
        }
    })
}

fn videos(pairs: &[(&str, Frame)]) -> HashMap<String, Frame> {
    pairs.iter().map(|(k, f)| (k.to_string(), f.clone())).collect()
}

fn draw_at(
    r: &SoftwareRenderer,
    slide: &Slide,
    size: (u32, u32),
    frames: &HashMap<String, Frame>,
    tick: u64,
) -> Frame {
    let mut widgets = WidgetSnapshot::new(None);
    widgets.now_ms = tick;
    r.render_with_widgets(slide, size, size, false, frames, widgets)
        .expect("render must succeed")
}

fn draw(r: &SoftwareRenderer, slide: &Slide, size: (u32, u32), frames: &HashMap<String, Frame>) -> Frame {
    draw_at(r, slide, size, frames, 1)
}

fn px(frame: &Frame, x: u32, y: u32) -> [u8; 4] {
    frame.pixel(x, y).expect("pixel in range")
}

/// 8×8 キャンバス全面のレイヤー 1 枚
fn full(filters: Vec<LayerFilter>) -> Slide {
    slide(vec![layer("l", "src", 0.0, 0.0, 8.0, 8.0, filters)])
}

/// 白一色の入力に color モード(背景色 #000000)を適用すると R がマット値になる
fn matte_probe(patch: &[(&str, &str)]) -> LayerFilter {
    let mut all = vec![("background_color", "\"#000000\"")];
    all.extend_from_slice(patch);
    removal("color", &all)
}

fn white() -> Frame {
    Frame::filled(8, 8, [255, 255, 255, 255])
}

fn heuristic(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let mut matte = vec![7u8; (w * h) as usize];
    heuristic_matte(SegmentInput { width: w, height: h, rgba }, &mut matte);
    matte
}

fn block_expected_matte() -> Vec<u8> {
    let mut expected = vec![0u8; 64];
    for y in 2..6 {
        for x in 2..6 {
            let corner = (x == 2 || x == 5) && (y == 2 || y == 5);
            if !corner {
                expected[y * 8 + x] = 255;
            }
        }
    }
    expected
}

// ---- 純関数 ----------------------------------------------------------------

#[test]
fn proxy_size_keeps_small_layers_and_caps_long_side_at_256() {
    assert_eq!(proxy_size(8, 8), (8, 8));
    assert_eq!(proxy_size(256, 256), (256, 256));
    assert_eq!(proxy_size(1920, 1080), (256, 144));
    assert_eq!(proxy_size(1080, 1920), (144, 256));
    assert_eq!(proxy_size(0, 100), (0, 0));
    assert_eq!(proxy_size(100, 0), (0, 0));
}

#[test]
fn heuristic_matte_keeps_distinct_center_and_drops_block_corners() {
    assert_eq!(heuristic(8, 8, &block().data), block_expected_matte());
}

#[test]
fn heuristic_matte_uniform_frame_is_background_and_isolated_pixel_is_removed() {
    let uniform = Frame::filled(8, 8, [90, 90, 90, 255]);
    assert_eq!(heuristic(8, 8, &uniform.data), vec![0u8; 64]);
    let mut dotted = uniform;
    dotted.set_pixel(4, 4, [250, 250, 250, 255]);
    assert_eq!(heuristic(8, 8, &dotted.data), vec![0u8; 64]);
}

#[test]
fn heuristic_matte_transparent_border_keeps_everything() {
    let clear = vec![0u8; 8 * 8 * 4];
    assert_eq!(heuristic(8, 8, &clear), vec![255u8; 64]);
}

#[test]
fn heuristic_matte_ramp_matches_thresholds() {
    for (d, expected) in [(48u8, 0u8), (96, 127), (144, 255)] {
        let frame = frame_from(16, 16, |x, y| {
            if (4..12).contains(&x) && (4..12).contains(&y) {
                [10 + d, 10, 10, 255]
            } else {
                [10, 10, 10, 255]
            }
        });
        let matte = heuristic(16, 16, &frame.data);
        assert_eq!(matte[8 * 16 + 8], expected, "d={d}");
        assert_eq!(matte[0], 0);
    }
}

#[test]
fn ema_step_matches_fixed_point_reference() {
    assert_eq!(smoothing_q(0.5), 128);
    assert_eq!(smoothing_q(0.0), 0);
    assert_eq!(smoothing_q(0.95), 243);
    assert_eq!(smoothing_q(2.0), 243);

    // S=0 の状態から 255 へ
    let mut state = vec![0u16];
    let got: Vec<u8> = (0..3).map(|_| ema_step(&mut state, &[255], 128)[0]).collect();
    assert_eq!(got, vec![128, 191, 223]);

    let mut state = vec![0u16; 3];
    assert_eq!(ema_step(&mut state, &[0, 37, 255], 0), vec![0, 37, 255]);
    assert_eq!(ema_step(&mut state, &[255, 0, 1], 0), vec![255, 0, 1]);

    let mut state = vec![0u16];
    let mut out = 0;
    for _ in 0..400 {
        out = ema_step(&mut state, &[255], 243)[0];
    }
    assert_eq!(out, 255);
    for _ in 0..400 {
        out = ema_step(&mut state, &[0], 243)[0];
    }
    assert_eq!(out, 0);
}

#[test]
fn feather_matte_is_inward_only_and_matches_reference_row() {
    let row = [0u8, 0, 0, 0, 255, 255, 255, 255];
    let out = feather_matte(&row, 8, 1, 1);
    assert_eq!(out, vec![0, 0, 0, 0, 85, 170, 255, 255]);
    assert_eq!(feather_matte(&row, 8, 1, 0), row.to_vec());
    assert_eq!(feather_matte(&[128; 64], 8, 8, 3), vec![128u8; 64]);
    let noise: Vec<u8> = (0..64u32).map(|i| (i * 97 % 256) as u8).collect();
    for r in 0..=FEATHER_MAX_RADIUS {
        let out = feather_matte(&noise, 8, 8, r);
        assert_eq!(out.len(), noise.len());
        assert!(out.iter().zip(&noise).all(|(a, b)| a <= b), "r={r}");
    }
    assert_eq!(feather_radius(0.0, 256, 144), 0);
    assert_eq!(feather_radius(0.25, 64, 64), 1);
    assert_eq!(feather_radius(1.0, 256, 256), 8);
}

// ---- レンダラ統合 ----------------------------------------------------------

#[test]
fn transparent_mode_multiplies_alpha_and_never_increases_it() {
    // 列ごとに 0 / 128 / 255
    let mock = Mock::new(|x, _, _| match x % 3 {
        0 => 0,
        1 => 128,
        _ => 255,
    });
    let r = renderer(&mock);
    // 不透明な黒地へ合成するので、出力の RGB は「色 × A' / 255」になる
    let frames = videos(&[("src", frame_from(8, 8, |_, _| [200, 100, 50, 200]))]);
    let s = full(vec![removal("transparent", &[])]);
    let before = draw(&r, &full(vec![]), (8, 8), &frames);
    let after = draw(&r, &s, (8, 8), &frames);
    for y in 0..8 {
        for x in 0..8 {
            let (a, b) = (px(&before, x, y), px(&after, x, y));
            assert!((0..3).all(|c| b[c] <= a[c]), "alpha increased at {x},{y}");
            match x % 3 {
                0 => assert_eq!(b, [0, 0, 0, 255]),
                1 => {
                    // round(200 * 128 / 255) = 100
                    for (c, value) in [200u32, 100, 50].into_iter().enumerate() {
                        let expected = (value * 100 + 127) / 255;
                        assert!(u32::from(b[c]).abs_diff(expected) <= 1, "{b:?} {expected}");
                    }
                }
                _ => assert_eq!(b, a),
            }
        }
    }
}

#[test]
fn color_mode_fills_background_and_preserves_alpha() {
    let mock = Mock::new(|x, _, _| if x < 4 { 0 } else { 255 });
    let r = renderer(&mock);
    let source = Frame::filled(8, 8, [200, 100, 50, 255]);
    let s = full(vec![removal("color", &[("background_color", "\"#102030\"")])]);
    let out = draw(&r, &s, (8, 8), &videos(&[("src", source)]));
    assert_eq!(px(&out, 0, 0), [16, 32, 48, 255]);
    assert_eq!(px(&out, 3, 7), [16, 32, 48, 255]);
    assert_eq!(px(&out, 4, 0), [200, 100, 50, 255]);
    assert_eq!(px(&out, 7, 7), [200, 100, 50, 255]);
}

#[test]
fn blur_mode_keeps_foreground_and_leaves_uniform_source_unchanged() {
    let mock = Mock::new(|x, _, _| if x < 4 { 0 } else { 255 });
    let r = renderer(&mock);
    let s = full(vec![removal("blur", &[("background_blur", "1.0")])]);
    let source = frame_from(8, 8, |x, y| {
        let v = if (x + y) % 2 == 0 { 255 } else { 0 };
        [v, v, v, 255]
    });
    let out = draw(&r, &s, (8, 8), &videos(&[("src", source.clone())]));
    for y in 0..8 {
        for x in 4..8 {
            assert_eq!(px(&out, x, y), px(&source, x, y), "foreground {x},{y}");
        }
    }
    assert!((0..8).any(|y| px(&out, 0, y) != px(&source, 0, y)), "background must be blurred");

    let uniform = Frame::filled(8, 8, [120, 80, 40, 255]);
    let out = draw(&r, &s, (8, 8), &videos(&[("src", uniform.clone())]));
    assert_eq!(out.data, uniform.data);
}

#[test]
fn strength_zero_or_disabled_filter_is_identity_without_segmenting() {
    let mock = Mock::constant(0);
    let r = renderer(&mock);
    let frames = videos(&[("src", gradient(8, 8))]);
    let baseline = draw(&r, &full(vec![]), (8, 8), &frames);
    let mut disabled = removal("transparent", &[]);
    disabled.enabled = false;
    for filter in [disabled, removal("transparent", &[("strength", "0.0")])] {
        let out = draw(&r, &full(vec![filter]), (8, 8), &frames);
        assert_eq!(out.data, baseline.data);
    }
    let stats = r.segment_stats();
    assert_eq!(stats.segment_calls, 0);
    assert_eq!(stats.states, 0);
}

#[test]
fn clipped_layer_matches_full_render_with_background_removal() {
    let mock = Mock::new(|x, y, _| if (x + y) % 3 == 0 { 0 } else { 255 });
    let r = renderer(&mock);
    let frames = videos(&[("src", gradient(8, 8))]);
    let at = |x: f32| slide(vec![layer("l", "src", x, 0.0, 8.0, 8.0, vec![removal("transparent", &[])])]);
    let clipped = draw(&r, &at(-4.0), (8, 8), &frames);
    let whole = draw(&r, &at(4.0), (16, 8), &frames);
    for y in 0..8 {
        for x in 0..4 {
            assert_eq!(px(&clipped, x, y), px(&whole, x + 8, y), "{x},{y}");
        }
    }
    assert!(r.segment_stats().segment_calls >= 1);
}

#[test]
fn filters_before_background_removal_feed_the_segmenter() {
    let mock = Mock::constant(255);
    let r = renderer(&mock);
    let source = gradient(8, 8);
    let s = full(vec![flip_horizontal(), removal("transparent", &[])]);
    draw(&r, &s, (8, 8), &videos(&[("src", source.clone())]));
    let inputs = mock.inputs.lock().unwrap();
    assert_eq!(inputs.len(), 1);
    let (w, h, rgba) = &inputs[0];
    assert_eq!((*w, *h), (8, 8));
    let flipped = frame_from(8, 8, |x, y| px(&source, 7 - x, y));
    assert_eq!(rgba, &flipped.data);
}

#[test]
fn same_tick_same_input_reuses_matte_without_resegmenting() {
    let mock = Mock::new(|x, _, _| if x < 4 { 0 } else { 255 });
    let r = renderer(&mock);
    let s = full(vec![removal("color", &[("temporal_smoothing", "0.5")])]);
    let frames = videos(&[("src", gradient(8, 8))]);
    let first = draw_at(&r, &s, (8, 8), &frames, 10);
    let second = draw_at(&r, &s, (8, 8), &frames, 10);
    assert_eq!(r.segment_stats().segment_calls, 1);
    assert_eq!(first.data, second.data);
}

#[test]
fn static_input_across_ticks_advances_smoothing_without_resegmenting() {
    // 初回は全面背景(raw=0)、入力を変えた 2 回目以降は raw=255 を静止させる
    let mock = Mock::new(|_, _, _| 255);
    let r = renderer(&mock);
    mock.fail.store(true, Ordering::SeqCst);
    let s = full(vec![matte_probe(&[("temporal_smoothing", "0.5")])]);
    let first_input = videos(&[("src", Frame::filled(8, 8, [254, 254, 254, 255]))]);
    assert_eq!(px(&draw_at(&r, &s, (8, 8), &first_input, 1), 3, 3)[0], 0);

    mock.fail.store(false, Ordering::SeqCst);
    let frames = videos(&[("src", white())]);
    let got: Vec<u8> = (2..5)
        .map(|tick| px(&draw_at(&r, &s, (8, 8), &frames, tick), 3, 3)[0])
        .collect();
    assert_eq!(got, vec![128, 191, 223]);
    assert_eq!(r.segment_stats().segment_calls, 2);
}

#[test]
fn temporal_state_is_isolated_per_layer_filter_and_proxy_size() {
    let mock = Mock::constant(255);
    let r = renderer(&mock);
    let s = slide(vec![layer(
        "l", "src", 0.0, 0.0, 8.0, 8.0,
        vec![matte_probe(&[("temporal_smoothing", "0.5")])],
    )]);
    let frames = videos(&[("src", white())]);
    let small = |tick| {
        let mut widgets = WidgetSnapshot::new(None);
        widgets.now_ms = tick;
        r.render_with_widgets(&s, (8, 8), (4, 4), false, &frames, widgets).unwrap()
    };

    // 8×8 のキーは raw=0 から、4×4 のキーは raw=255 から始める
    mock.fail.store(true, Ordering::SeqCst);
    assert_eq!(px(&draw_at(&r, &s, (8, 8), &videos(&[("src", gradient(8, 8))]), 1), 7, 7)[0], 0);
    mock.fail.store(false, Ordering::SeqCst);

    let mut large = Vec::new();
    for tick in 2..5 {
        assert_eq!(px(&small(tick), 1, 1)[0], 255, "4×4 の状態は独立");
        large.push(px(&draw_at(&r, &s, (8, 8), &frames, tick), 3, 3)[0]);
    }
    assert_eq!(large, vec![128, 191, 223]);
    assert_eq!(r.segment_stats().states, 2);
}

#[test]
fn matte_cache_is_bounded() {
    let mock = Mock::constant(255);
    let r = renderer(&mock);
    let frames = videos(&[("src", gradient(8, 8))]);
    for i in 0..(MAX_MATTE_STATES + 8) {
        let s = slide(vec![layer(
            &format!("layer-{i}"), "src", 0.0, 0.0, 8.0, 8.0,
            vec![removal("transparent", &[])],
        )]);
        draw_at(&r, &s, (8, 8), &frames, i as u64);
    }
    let stats = r.segment_stats();
    assert!(stats.states <= MAX_MATTE_STATES, "states={}", stats.states);
    assert!(stats.states > 0);
}

#[test]
fn segmenter_error_fails_closed_then_holds_last_matte() {
    let mock = Mock::new(|x, _, _| if x < 4 { 0 } else { 255 });
    let r = renderer(&mock);
    let s = full(vec![matte_probe(&[])]);

    mock.fail.store(true, Ordering::SeqCst);
    let out = draw_at(&r, &s, (8, 8), &videos(&[("src", white())]), 1);
    assert!(out.data.chunks(4).all(|p| p == [0, 0, 0, 255]), "初回失敗は全面背景");
    assert_eq!(r.segment_stats().failures, 1);

    mock.fail.store(false, Ordering::SeqCst);
    let other = videos(&[("src", Frame::filled(8, 8, [254, 254, 254, 255]))]);
    let good = draw_at(&r, &s, (8, 8), &other, 2);
    assert_eq!(px(&good, 0, 0)[0], 0);
    assert_eq!(px(&good, 7, 0)[0], 254);

    mock.fail.store(true, Ordering::SeqCst);
    let held = draw_at(&r, &s, (8, 8), &videos(&[("src", white())]), 3);
    assert_eq!(px(&held, 0, 0)[0], 0);
    assert_eq!(px(&held, 7, 0)[0], 255);
    assert_eq!(r.segment_stats().failures, 2);
}

#[test]
fn segmenter_panic_is_contained_and_renderer_stays_usable() {
    let mock = Mock::constant(255);
    let r = renderer(&mock);
    let s = full(vec![matte_probe(&[])]);
    mock.panic.store(true, Ordering::SeqCst);
    let out = draw_at(&r, &s, (8, 8), &videos(&[("src", white())]), 1);
    assert_eq!(px(&out, 4, 4), [0, 0, 0, 255]);
    assert!(r.segment_stats().failures >= 1);

    mock.panic.store(false, Ordering::SeqCst);
    let other = videos(&[("src", Frame::filled(8, 8, [254, 254, 254, 255]))]);
    let out = draw_at(&r, &s, (8, 8), &other, 2);
    assert_eq!(px(&out, 4, 4)[0], 254);
}

#[test]
fn privacy_mask_layers_ignore_background_removal_and_never_segment() {
    let frames = videos(&[("src", gradient(8, 8))]);
    for (group, blur_radius) in [(Some(PRIVACY_GROUP), 0.0f32), (None, 4.0)] {
        let mock = Mock::constant(0);
        let r = renderer(&mock);
        let mut plain = full(vec![]);
        plain.layers[0].group_id = group.map(Into::into);
        plain.layers[0].transform.blur_radius = blur_radius;
        let mut filtered = plain.clone();
        filtered.layers[0].filters = vec![removal("transparent", &[])];
        let a = draw(&r, &plain, (8, 8), &frames);
        let b = draw(&r, &filtered, (8, 8), &frames);
        assert_eq!(a.data, b.data);
        let stats = r.segment_stats();
        assert_eq!(stats.segment_calls, 0);
        assert_eq!(stats.states, 0);
    }
}

#[test]
fn background_removal_cannot_reveal_pixels_under_a_privacy_mask() {
    let mock = Mock::constant(0);
    let r = renderer(&mock);
    let frames = videos(&[
        ("src", gradient(8, 8)),
        ("secret", Frame::filled(8, 8, [255, 0, 255, 255])),
    ]);
    let mut mask = Layer::new("mask", "mask", LayerKind::ColorCard { color: "#008000".into() })
        .with_transform(Transform {
            x: 2.0, y: 2.0, width: 4.0, height: 4.0, z_index: 10, ..Transform::default()
        });
    mask.group_id = Some(PRIVACY_GROUP.into());
    let under = layer("under", "secret", 0.0, 0.0, 8.0, 8.0, vec![]);
    let upper = |filters| layer("upper", "src", 0.0, 0.0, 8.0, 8.0, filters);
    let plain = slide(vec![under.clone(), upper(vec![]), mask.clone()]);
    let filtered = slide(vec![under, upper(vec![removal("transparent", &[])]), mask]);
    let a = draw(&r, &plain, (8, 8), &frames);
    let b = draw(&r, &filtered, (8, 8), &frames);
    for y in 2..6 {
        for x in 2..6 {
            assert_eq!(px(&a, x, y), px(&b, x, y), "{x},{y}");
        }
    }
    assert_ne!(a.data, b.data, "マスク外では背景透過が効く");
}

#[test]
fn background_removal_routes_frame_to_software_path() {
    let frames = videos(&[("src", gradient(8, 8))]);
    let limits = GpuLimits { max_texture_dimension: 8192 };
    let mut disabled = removal("transparent", &[]);
    disabled.enabled = false;
    for filter in [removal("transparent", &[]), disabled] {
        let s = full(vec![filter]);
        let path = plan_frame(&s, (8, 8), (8, 8), false, &frames, &limits).unwrap();
        assert!(matches!(path, FramePath::Software(CpuReason::UnsupportedFilter)));
    }
}

#[test]
fn concurrent_renders_share_matte_cache_without_deadlock() {
    let mock = Mock::new(|x, y, _| if (x + y) % 2 == 0 { 0 } else { 255 });
    let r = Arc::new(renderer(&mock));
    let make = |i: usize| {
        slide(vec![layer(
            &format!("layer-{}", i % 3), "src", 0.0, 0.0, 8.0, 8.0,
            vec![removal("transparent", &[])],
        )])
    };
    let frames = Arc::new(videos(&[("src", gradient(8, 8))]));
    let reference = draw(&renderer(&mock), &make(0), (8, 8), &frames).data;
    let (tx, rx) = std::sync::mpsc::channel();
    for i in 0..8 {
        let (r, frames, tx, s) = (r.clone(), frames.clone(), tx.clone(), make(i));
        std::thread::spawn(move || {
            let outputs: Vec<_> = (0..20)
                .map(|t| draw_at(&r, &s, (8, 8), &frames, t).data)
                .collect();
            let _ = tx.send(outputs);
        });
    }
    drop(tx);
    for _ in 0..8 {
        let outputs = rx.recv_timeout(Duration::from_secs(10)).expect("render finished in time");
        assert!(outputs.iter().all(|o| o == &reference));
    }
}

#[test]
fn degenerate_and_oversized_layers_do_not_panic() {
    let mock = Mock::constant(255);
    let r = renderer(&mock);
    let filter = removal("blur", &[("edge_feather", "1.0")]);
    let frames = videos(&[("src", gradient(8, 8)), ("clear", Frame::filled(8, 8, [0, 0, 0, 0]))]);
    let cases = [
        layer("one", "src", 0.0, 0.0, 1.0, 1.0, vec![filter.clone()]),
        layer("clear", "clear", 0.0, 0.0, 8.0, 8.0, vec![filter.clone()]),
        layer("huge", "src", -3000.0, -3000.0, 6000.0, 4000.0, vec![filter.clone()]),
        layer("far", "src", 100_000.0, 100_000.0, 50_000.0, 50_000.0, vec![filter]),
    ];
    for case in cases {
        draw(&r, &slide(vec![case]), (8, 8), &frames);
    }
    let inputs = mock.inputs.lock().unwrap();
    assert!(!inputs.is_empty());
    assert!(inputs
        .iter()
        .all(|(w, h, _)| *w <= SEGMENT_MAX_SIDE && *h <= SEGMENT_MAX_SIDE));
}

#[test]
fn default_segmenter_is_builtin_heuristic() {
    assert_eq!(HeuristicSegmenter.name(), "builtin-heuristic");
    assert!(!HeuristicSegmenter.is_model());
    let r = SoftwareRenderer::with_style(style());
    let s = full(vec![removal("color", &[("background_color", "\"#ff0000\"")])]);
    let out = draw(&r, &s, (8, 8), &videos(&[("src", block())]));
    let expected = block_expected_matte();
    let source = block();
    for y in 0..8u32 {
        for x in 0..8u32 {
            let want = if expected[(y * 8 + x) as usize] == 255 {
                px(&source, x, y)
            } else {
                [255, 0, 0, 255]
            };
            assert_eq!(px(&out, x, y), want, "{x},{y}");
        }
    }
    assert_eq!(r.segment_stats().segment_calls, 1);
}
