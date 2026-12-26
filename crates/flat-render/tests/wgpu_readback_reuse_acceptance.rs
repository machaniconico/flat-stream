//! v0.5.0 E2 acceptance tests for the wgpu read-back (staging) buffer reuse (W01..W17).
//!
//! `SoftwareRenderer` is the oracle. Every test needs a GPU adapter and starts with
//! `let Some(gpu) = gpu() else { return; };`; it is skipped (with a `SKIP:` line) when no adapter
//! exists, unless `FLAT_RENDER_REQUIRE_GPU=1` is set. W16 is a compile-time check and always runs.
//!
//! The cache key is `(width, height)` and the size of one entry is `align256(width * 4) * height`.

use std::collections::HashMap;

use flat_core::{Layer, LayerFilter, LayerFilterKind, LayerKind, Project, Slide, Transform};
use flat_render::{
    plan_frame, Frame, FramePath, Renderer, SoftwareRenderer, WgpuInitError, WgpuRenderer,
};

// ---------------------------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------------------------

const TOL_FLAT: i32 = 2;

const RGBY: [&str; 4] = ["#ff0000", "#00ff00", "#0000ff", "#ffff00"];
const CYAN_SET: [&str; 4] = ["#00ffff", "#ff00ff", "#ffffff", "#808080"];
const MUTED: [&str; 4] = ["#800000", "#008000", "#000080", "#808000"];

fn sw() -> SoftwareRenderer {
    SoftwareRenderer::new()
}

fn no_frames() -> HashMap<String, Frame> {
    HashMap::new()
}

fn max_diff(a: &Frame, b: &Frame) -> i32 {
    assert_eq!((a.width, a.height), (b.width, b.height), "frame sizes differ");
    a.data
        .iter()
        .zip(&b.data)
        .map(|(x, y)| (i32::from(*x) - i32::from(*y)).abs())
        .max()
        .unwrap_or(0)
}

/// Fraction of pixels where any channel differs by more than `tol`.
fn outliers(a: &Frame, b: &Frame, tol: i32) -> f64 {
    assert_eq!((a.width, a.height), (b.width, b.height), "frame sizes differ");
    let total = a.data.len() / 4;
    if total == 0 {
        return 0.0;
    }
    let bad = a
        .data
        .chunks_exact(4)
        .zip(b.data.chunks_exact(4))
        .filter(|(p, q)| {
            p.iter()
                .zip(q.iter())
                .any(|(x, y)| (i32::from(*x) - i32::from(*y)).abs() > tol)
        })
        .count();
    bad as f64 / total as f64
}

fn expect_flat(label: &str, got: &Frame, oracle: &Frame) {
    assert!(
        outliers(got, oracle, TOL_FLAT) <= 0.002,
        "{label}: differs from software ({:.4} outliers over {TOL_FLAT}, max diff {})",
        outliers(got, oracle, TOL_FLAT),
        max_diff(got, oracle)
    );
}

/// Byte-for-byte equality without dumping megabytes of pixels on failure.
fn assert_bytes_eq(label: &str, got: &Frame, oracle: &Frame) {
    assert_eq!(
        (got.width, got.height),
        (oracle.width, oracle.height),
        "{label}: frame sizes differ"
    );
    assert!(
        got.data == oracle.data,
        "{label}: bytes differ (max diff {})",
        max_diff(got, oracle)
    );
}

fn assert_px(frame: &Frame, x: i32, y: i32, expected: [u8; 4], tol: i32) {
    let got = frame
        .pixel(x, y)
        .unwrap_or_else(|| panic!("pixel ({x},{y}) outside {}x{}", frame.width, frame.height));
    for (channel, (g, e)) in got.iter().zip(expected).enumerate() {
        assert!(
            (i32::from(*g) - i32::from(e)).abs() <= tol,
            "pixel ({x},{y}) channel {channel}: got {got:?}, expected {expected:?} (tol {tol})"
        );
    }
}

/// `None` unless a usable adapter exists. Init failures other than "no adapter" always panic.
fn gpu() -> Option<WgpuRenderer> {
    match WgpuRenderer::try_new() {
        Ok(renderer) => Some(renderer),
        Err(err @ (WgpuInitError::NoAdapter | WgpuInitError::Limits(_))) => {
            let required = std::env::var("FLAT_RENDER_REQUIRE_GPU").is_ok_and(|v| v == "1");
            if required {
                panic!("FLAT_RENDER_REQUIRE_GPU=1 but no usable GPU: {err}");
            }
            eprintln!("SKIP: {err}");
            None
        }
        Err(err) => panic!("WgpuRenderer::try_new failed unexpectedly: {err}"),
    }
}

// ---------------------------------------------------------------------------------------------
// Staging-cache bookkeeping
// ---------------------------------------------------------------------------------------------

fn align256(n: u64) -> u64 {
    n.div_ceil(256) * 256
}

/// Size of one cached read-back buffer for a `width` x `height` frame.
fn staging_bytes(width: u32, height: u32) -> u64 {
    align256(u64::from(width) * 4) * u64::from(height)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stats {
    allocations: u64,
    cached: usize,
    bytes: u64,
}

fn stats(gpu: &WgpuRenderer) -> Stats {
    Stats {
        allocations: gpu.staging_buffer_allocations(),
        cached: gpu.staging_buffers_cached(),
        bytes: gpu.staging_buffer_bytes_cached(),
    }
}

// ---------------------------------------------------------------------------------------------
// Fixtures (built from the public flat-core API only)
// ---------------------------------------------------------------------------------------------

fn rect(x: f32, y: f32, w: f32, h: f32) -> Transform {
    Transform::new(x, y, w, h)
}

fn card(id: &str, color: &str, transform: Transform) -> Layer {
    let kind = LayerKind::ColorCard {
        color: color.to_string(),
    };
    Layer::new(id, id, kind).with_transform(transform)
}

fn slide(background: &str, layers: Vec<Layer>) -> Slide {
    let mut slide = Slide::new("s", "S");
    slide.background = background.to_string();
    slide.layers = layers;
    slide
}

fn with_luma_key(mut layer: Layer) -> Layer {
    layer.filters = vec![LayerFilter {
        id: "f0".to_string(),
        enabled: true,
        kind: LayerFilterKind::LumaKey {
            luma_min: 0.2,
            luma_max: 1.0,
            luma_min_smooth: 0.0,
            luma_max_smooth: 0.0,
        },
    }];
    layer
}

fn project_for(slide: Slide, width: u32, height: u32) -> Project {
    let mut project = Project::new("p");
    project.canvas_width = width;
    project.canvas_height = height;
    project.dual_canvas.landscape.width = width;
    project.dual_canvas.landscape.height = height;
    project.dual_canvas.portrait.width = height;
    project.dual_canvas.portrait.height = width;
    project.slides.push(slide);
    project
}

/// One colour covering the whole `w` x `h` canvas.
fn solid(w: u32, h: u32, color: &str) -> Slide {
    let transform = Transform::full_canvas(w as f32, h as f32);
    slide("#000000", vec![card("solid", color, transform)])
}

/// Four colour quadrants with integer boundaries (`w` and `h` must be at least 2).
fn quads(w: u32, h: u32, colors: [&str; 4]) -> Slide {
    let (hw, hh) = ((w / 2) as f32, (h / 2) as f32);
    let (rw, rh) = ((w - w / 2) as f32, (h - h / 2) as f32);
    slide(
        "#000000",
        vec![
            card("tl", colors[0], rect(0.0, 0.0, hw, hh)),
            card("tr", colors[1], rect(hw, 0.0, rw, hh)),
            card("bl", colors[2], rect(0.0, hh, hw, rh)),
            card("br", colors[3], rect(hw, hh, rw, rh)),
        ],
    )
}

/// Four horizontal bands, split into a left and a right column when `w >= 2`. Every edge sits on
/// an integer pixel boundary, so a row-stride or row-padding bug shifts visible colours.
fn banded_scene(w: u32, h: u32) -> Slide {
    const PALETTE: [&str; 8] = [
        "#ff0000", "#00ff00", "#0000ff", "#ffff00", "#00ffff", "#ff00ff", "#ffffff", "#808080",
    ];
    let columns: Vec<(u32, u32)> = if w >= 2 {
        vec![(0, w / 2), (w / 2, w - w / 2)]
    } else {
        vec![(0, w)]
    };
    let band_h = h / 4;
    let mut layers = Vec::new();
    for (column, &(x, cw)) in columns.iter().enumerate() {
        for band in 0..4u32 {
            let color = PALETTE[(column * 4 + band as usize) % PALETTE.len()];
            let transform = rect(x as f32, (band * band_h) as f32, cw as f32, band_h as f32);
            layers.push(card(&format!("c{column}b{band}"), color, transform));
        }
    }
    slide("#000000", layers)
}

// ---------------------------------------------------------------------------------------------
// GPU-path helpers
// ---------------------------------------------------------------------------------------------

fn plans_on_gpu(gpu: &WgpuRenderer, scene: &Slide, source: (u32, u32), target: (u32, u32)) -> bool {
    matches!(
        plan_frame(scene, source, target, false, &no_frames(), &gpu.limits()),
        Ok(FramePath::Gpu)
    )
}

fn assert_gpu_plan(gpu: &WgpuRenderer, scene: &Slide, size: (u32, u32)) {
    let plan = plan_frame(scene, size, size, false, &no_frames(), &gpu.limits());
    assert!(
        matches!(plan, Ok(FramePath::Gpu)),
        "scene {size:?} must plan onto the GPU path, got {plan:?}"
    );
}

/// Renders on the GPU path, asserting the plan and that exactly one GPU frame completed.
fn gpu_render(gpu: &WgpuRenderer, scene: &Slide, size: (u32, u32)) -> Frame {
    assert_gpu_plan(gpu, scene, size);
    let before = gpu.gpu_frame_count();
    let out = gpu
        .render_canvas(scene, size, size, false, &no_frames())
        .expect("gpu render_canvas");
    assert_eq!(
        gpu.gpu_frame_count(),
        before + 1,
        "{size:?}: the GPU path must complete exactly one frame"
    );
    assert_eq!((out.width, out.height), size, "output size");
    assert_eq!(
        out.data.len(),
        size.0 as usize * size.1 as usize * 4,
        "{size:?}: data length"
    );
    out
}

fn sw_render(scene: &Slide, size: (u32, u32)) -> Frame {
    sw()
        .render_canvas(scene, size, size, false, &no_frames())
        .expect("software render_canvas")
}

// =============================================================================================
// Tests
// =============================================================================================

#[test]
fn counters_start_at_zero_before_any_gpu_frame() {
    let Some(gpu) = gpu() else { return; };
    assert_eq!(gpu.staging_buffer_allocations(), 0, "allocations");
    assert_eq!(gpu.staging_buffers_cached(), 0, "cached");
    assert_eq!(gpu.staging_buffer_bytes_cached(), 0, "bytes cached");
    assert_eq!(gpu.gpu_frame_count(), 0, "no GPU frame yet");
}

#[test]
fn first_gpu_frame_allocates_exactly_one_staging_buffer() {
    let Some(gpu) = gpu() else { return; };
    let size = (192, 108);
    let scene = quads(size.0, size.1, RGBY);
    let out = gpu_render(&gpu, &scene, size);
    expect_flat("first frame", &out, &sw_render(&scene, size));
    assert_eq!(
        stats(&gpu),
        Stats {
            allocations: 1,
            cached: 1,
            bytes: staging_bytes(size.0, size.1),
        }
    );
}

#[test]
fn repeated_same_size_frames_do_not_allocate() {
    let Some(gpu) = gpu() else { return; };
    let size = (64, 64);
    let scene = quads(size.0, size.1, RGBY);
    for _ in 0..100 {
        let _ = gpu_render(&gpu, &scene, size);
    }
    assert_eq!(gpu.gpu_frame_count(), 100, "every frame must take the GPU path");
    assert_eq!(gpu.staging_buffer_allocations(), 1, "one buffer for 100 frames");
    assert_eq!(gpu.staging_buffers_cached(), 1);
}

#[test]
fn new_resolution_allocates_once_and_keeps_previous_cached() {
    let Some(gpu) = gpu() else { return; };
    let (a, b) = ((64, 48), (96, 64));
    let scene_a = quads(a.0, a.1, RGBY);
    let scene_b = quads(b.0, b.1, CYAN_SET);

    let _ = gpu_render(&gpu, &scene_a, a);
    assert_eq!(gpu.staging_buffer_allocations(), 1, "A allocates");

    let _ = gpu_render(&gpu, &scene_b, b);
    assert_eq!(gpu.staging_buffer_allocations(), 2, "B allocates once");
    assert_eq!(gpu.staging_buffers_cached(), 2, "A stays cached next to B");
    assert_eq!(
        gpu.staging_buffer_bytes_cached(),
        staging_bytes(a.0, a.1) + staging_bytes(b.0, b.1)
    );

    for _ in 0..5 {
        let _ = gpu_render(&gpu, &scene_b, b);
    }
    assert_eq!(gpu.staging_buffer_allocations(), 2, "repeating B must not allocate");
    assert_eq!(gpu.staging_buffers_cached(), 2);
}

#[test]
fn alternating_two_resolutions_never_reallocates() {
    let Some(gpu) = gpu() else { return; };
    let (a, b) = ((64, 48), (48, 64));
    let scene_a = quads(a.0, a.1, RGBY);
    let scene_b = quads(b.0, b.1, CYAN_SET);
    for _ in 0..50 {
        let _ = gpu_render(&gpu, &scene_a, a);
        let _ = gpu_render(&gpu, &scene_b, b);
    }
    assert_eq!(gpu.gpu_frame_count(), 100);
    assert_eq!(gpu.staging_buffer_allocations(), 2, "A/B alternation reuses both buffers");
    assert_eq!(gpu.staging_buffers_cached(), 2);
}

#[test]
fn render_dual_allocates_two_buffers_once() {
    let Some(gpu) = gpu() else { return; };
    let scene = quads(192, 108, RGBY);
    assert_gpu_plan(&gpu, &scene, (192, 108));
    let project = project_for(scene, 192, 108);

    let frames_before = gpu.gpu_frame_count();
    let allocations_before = gpu.staging_buffer_allocations();
    let dual = gpu.render_dual(&project, 0).expect("gpu render_dual");
    assert!(
        gpu.gpu_frame_count() >= frames_before + 2,
        "both canvases must take the GPU path"
    );
    assert_eq!((dual.landscape.width, dual.landscape.height), (192, 108));
    assert_eq!((dual.portrait.width, dual.portrait.height), (108, 192));
    assert_eq!(
        gpu.staging_buffer_allocations(),
        allocations_before + 2,
        "one buffer per canvas"
    );
    assert_eq!(gpu.staging_buffers_cached(), 2);
    assert_eq!(
        gpu.staging_buffer_bytes_cached(),
        staging_bytes(192, 108) + staging_bytes(108, 192)
    );

    let settled = gpu.staging_buffer_allocations();
    for _ in 0..10 {
        let again = gpu.render_dual(&project, 0).expect("gpu render_dual");
        assert_eq!((again.landscape.width, again.landscape.height), (192, 108));
        assert_eq!((again.portrait.width, again.portrait.height), (108, 192));
    }
    assert_eq!(
        gpu.staging_buffer_allocations(),
        settled,
        "later render_dual calls must reuse both buffers"
    );
}

#[test]
fn cache_is_bounded_and_evicts_least_recently_used() {
    let Some(gpu) = gpu() else { return; };
    let capacity = WgpuRenderer::STAGING_BUFFER_CACHE_CAPACITY;
    assert!(capacity >= 1, "the cache must hold at least one buffer");

    // capacity + 1 distinct small sizes: s0 is the oldest, the last one the most recent.
    let sizes: Vec<(u32, u32)> = (0..=capacity as u32).map(|i| (32 + i, 32)).collect();
    let scenes: Vec<Slide> = sizes
        .iter()
        .map(|&(w, h)| quads(w, h, RGBY))
        .collect();
    for (scene, &size) in scenes.iter().zip(&sizes) {
        let _ = gpu_render(&gpu, scene, size);
        assert!(
            gpu.staging_buffers_cached() <= capacity,
            "cached {} exceeds capacity {capacity} after {size:?}",
            gpu.staging_buffers_cached()
        );
        assert!(gpu.staging_buffer_bytes_cached() <= WgpuRenderer::STAGING_BUFFER_CACHE_MAX_BYTES);
    }
    let total = sizes.len() as u64;
    assert_eq!(gpu.staging_buffer_allocations(), total, "every new size allocates once");
    assert_eq!(gpu.staging_buffers_cached(), capacity, "the cache is full, not larger");

    let last = sizes.len() - 1;
    let _ = gpu_render(&gpu, &scenes[last], sizes[last]);
    assert_eq!(gpu.staging_buffer_allocations(), total, "the newest size is still cached");

    // The oldest size was evicted: rendering it allocates again and evicts the next oldest (s1).
    let _ = gpu_render(&gpu, &scenes[0], sizes[0]);
    assert_eq!(gpu.staging_buffer_allocations(), total + 1, "the oldest size was evicted");

    // s2 is the new oldest survivor and must still be cached; s1 was evicted by the line above.
    let _ = gpu_render(&gpu, &scenes[2.min(last)], sizes[2.min(last)]);
    assert_eq!(
        gpu.staging_buffer_allocations(),
        total + 1,
        "the eviction order must follow least recent use"
    );
    if capacity >= 3 {
        let _ = gpu_render(&gpu, &scenes[1], sizes[1]);
        assert_eq!(
            gpu.staging_buffer_allocations(),
            total + 2,
            "s1 was the least recently used entry and must have been evicted"
        );
    }
    assert!(gpu.staging_buffers_cached() <= capacity);
}

#[test]
fn cache_respects_byte_budget() {
    let Some(gpu) = gpu() else { return; };
    let max = WgpuRenderer::STAGING_BUFFER_CACHE_MAX_BYTES;
    let sizes: [(u32, u32); 3] = [(3840, 2160), (2160, 3840), (3840, 2152)];
    let scenes: Vec<Slide> = sizes.iter().map(|&(w, h)| solid(w, h, "#336699")).collect();

    for (scene, &size) in scenes.iter().zip(&sizes) {
        if !plans_on_gpu(&gpu, scene, size, size) {
            eprintln!("SKIP: {size:?} does not plan onto the GPU path on this adapter");
            return;
        }
    }
    // The fixture only makes sense when each buffer fits but the three together do not.
    let total: u64 = sizes.iter().map(|&(w, h)| staging_bytes(w, h)).sum();
    for &(w, h) in &sizes {
        assert!(staging_bytes(w, h) <= max, "{w}x{h} must fit the byte budget on its own");
    }
    assert!(total > max, "the three 4K sizes must exceed the byte budget together");

    for (scene, &size) in scenes.iter().zip(&sizes) {
        let out = gpu_render(&gpu, scene, size);
        assert_eq!((out.width, out.height), size);
        drop(out);
        assert!(
            gpu.staging_buffer_bytes_cached() <= max,
            "{size:?}: cached {} bytes exceed the budget {max}",
            gpu.staging_buffer_bytes_cached()
        );
    }
    assert_eq!(gpu.staging_buffer_allocations(), 3, "three distinct sizes allocate three times");

    // The first size was evicted to stay inside the budget, so it allocates again.
    let out = gpu_render(&gpu, &scenes[0], sizes[0]);
    drop(out);
    assert_eq!(
        gpu.staging_buffer_allocations(),
        4,
        "the least recently used 4K size must have been evicted"
    );
    assert!(gpu.staging_buffer_bytes_cached() <= max);
}

#[test]
fn oversized_frame_is_not_retained() {
    let Some(gpu) = gpu() else { return; };
    let size = (7680, 4320);
    let scene = solid(size.0, size.1, "#336699");
    if !plans_on_gpu(&gpu, &scene, size, size) {
        eprintln!("SKIP: {size:?} does not plan onto the GPU path on this adapter");
        return;
    }
    assert!(
        staging_bytes(size.0, size.1) > WgpuRenderer::STAGING_BUFFER_CACHE_MAX_BYTES,
        "the fixture must exceed the byte budget on its own"
    );

    let before = stats(&gpu);
    for _ in 0..2 {
        let out = gpu_render(&gpu, &scene, size);
        drop(out);
    }
    let after = stats(&gpu);
    assert_eq!(
        after.allocations,
        before.allocations + 2,
        "an oversized buffer is never reused, so every frame allocates"
    );
    assert_eq!(after.bytes, before.bytes, "bytes cached must not change");
    assert_eq!(after.cached, before.cached, "no entry may be retained");
}

#[test]
fn reused_buffer_output_matches_software_renderer() {
    let Some(gpu) = gpu() else { return; };
    let size = (64, 64);
    let red = solid(size.0, size.1, "#ff0000");
    let blue = solid(size.0, size.1, "#0000ff");

    let first = gpu_render(&gpu, &red, size);
    assert_px(&first, 32, 32, [255, 0, 0, 255], TOL_FLAT);
    expect_flat("first (red)", &first, &sw_render(&red, size));

    let second = gpu_render(&gpu, &blue, size);
    assert_eq!(gpu.staging_buffer_allocations(), 1, "the second frame must reuse the buffer");
    assert_px(&second, 32, 32, [0, 0, 255, 255], TOL_FLAT);
    expect_flat("second (blue)", &second, &sw_render(&blue, size));
    let leftover_red = second
        .data
        .chunks_exact(4)
        .filter(|p| p[0] > 200 && p[1] < 50 && p[2] < 50)
        .count();
    assert_eq!(leftover_red, 0, "{leftover_red} red pixels leaked from the previous frame");
}

#[test]
fn reused_buffer_is_byte_identical_to_first_render() {
    let Some(gpu) = gpu() else { return; };
    let (x, y) = ((64, 48), (80, 40));
    let scene_x = quads(x.0, x.1, RGBY);
    let scene_y = quads(y.0, y.1, CYAN_SET);

    let first = gpu_render(&gpu, &scene_x, x);
    expect_flat("X first", &first, &sw_render(&scene_x, x));
    let middle = gpu_render(&gpu, &scene_y, y);
    expect_flat("Y", &middle, &sw_render(&scene_y, y));
    let third = gpu_render(&gpu, &scene_x, x);

    assert_bytes_eq("X again", &third, &first);
    assert_eq!(gpu.staging_buffer_allocations(), 2, "X, Y and X again need two buffers");
}

#[test]
fn row_padding_sizes_roundtrip_through_reuse() {
    let Some(gpu) = gpu() else { return; };
    for width in [1u32, 63, 65, 90, 333] {
        let size = (width, 8);
        let scene = banded_scene(size.0, size.1);
        let oracle = sw_render(&scene, size);

        let first = gpu_render(&gpu, &scene, size);
        assert_eq!(first.data.len(), width as usize * 8 * 4, "width {width}: data length");
        expect_flat(&format!("width {width} (allocating)"), &first, &oracle);

        let allocations = gpu.staging_buffer_allocations();
        let second = gpu_render(&gpu, &scene, size);
        assert_eq!(second.data.len(), width as usize * 8 * 4, "width {width}: data length");
        expect_flat(&format!("width {width} (reused)"), &second, &oracle);
        assert_eq!(
            gpu.staging_buffer_allocations(),
            allocations,
            "width {width}: the second render must reuse the buffer"
        );
    }
}

#[test]
fn same_pixel_count_different_shape_is_distinct_entry() {
    let Some(gpu) = gpu() else { return; };
    let (wide, tall) = ((64, 32), (32, 64));
    let scene_wide = quads(wide.0, wide.1, RGBY);
    let scene_tall = quads(tall.0, tall.1, CYAN_SET);

    let out_wide = gpu_render(&gpu, &scene_wide, wide);
    let out_tall = gpu_render(&gpu, &scene_tall, tall);
    assert_eq!(gpu.staging_buffer_allocations(), 2, "64x32 and 32x64 are different keys");
    assert_eq!(gpu.staging_buffers_cached(), 2);

    assert_eq!((out_wide.width, out_wide.height), wide);
    assert_eq!((out_tall.width, out_tall.height), tall);
    expect_flat("64x32", &out_wide, &sw_render(&scene_wide, wide));
    expect_flat("32x64", &out_tall, &sw_render(&scene_tall, tall));

    let again_wide = gpu_render(&gpu, &scene_wide, wide);
    let again_tall = gpu_render(&gpu, &scene_tall, tall);
    assert_eq!(gpu.staging_buffer_allocations(), 2, "both shapes stay cached");
    assert_bytes_eq("64x32 again", &again_wide, &out_wide);
    assert_bytes_eq("32x64 again", &again_tall, &out_tall);
}

#[test]
fn software_fallback_frames_do_not_touch_staging_counters() {
    let Some(gpu) = gpu() else { return; };
    let size = (192, 108);
    let keyed = with_luma_key(card("keyed", "#ff0000", Transform::full_canvas(192.0, 108.0)));
    let scene = slide("#000000", vec![keyed]);
    let plan = plan_frame(&scene, size, size, false, &no_frames(), &gpu.limits());
    assert!(
        matches!(plan, Ok(FramePath::Software(_))),
        "a luma key must plan onto the software path, got {plan:?}"
    );

    let counters_before = stats(&gpu);
    let frames_before = gpu.gpu_frame_count();
    for round in 0..3 {
        let out = gpu
            .render_canvas(&scene, size, size, false, &no_frames())
            .expect("software-path render_canvas");
        assert_bytes_eq(&format!("round {round}"), &out, &sw_render(&scene, size));
    }
    assert_eq!(stats(&gpu), counters_before, "software frames must not touch the cache");
    assert_eq!(gpu.gpu_frame_count(), frames_before, "software frames are not GPU frames");
    assert_eq!(counters_before.allocations, 0);
    assert_eq!(counters_before.cached, 0);
}

#[test]
fn concurrent_renders_share_cache_without_extra_allocations() {
    const THREADS: usize = 4;
    const FRAMES_PER_THREAD: usize = 25;

    let Some(gpu) = gpu() else { return; };
    let cases: Vec<((u32, u32), Slide, Frame)> = [((80u32, 48u32), RGBY), ((48, 80), CYAN_SET)]
        .into_iter()
        .map(|(size, colors)| {
            let scene = quads(size.0, size.1, colors);
            assert_gpu_plan(&gpu, &scene, size);
            let oracle = sw_render(&scene, size);
            (size, scene, oracle)
        })
        .collect();

    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..THREADS)
            .map(|thread| {
                let gpu = &gpu;
                let cases = &cases;
                scope.spawn(move || {
                    for i in 0..FRAMES_PER_THREAD {
                        let (size, scene, oracle) = &cases[(thread + i) % cases.len()];
                        let out = gpu
                            .render_canvas(scene, *size, *size, false, &no_frames())
                            .expect("concurrent render_canvas");
                        assert_eq!((out.width, out.height), *size, "concurrent output size");
                        assert!(out.is_valid(), "concurrent output must be a valid frame");
                        expect_flat("concurrent frame", &out, oracle);
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().expect("a render thread panicked");
        }
    });

    assert_eq!(
        gpu.gpu_frame_count(),
        (THREADS * FRAMES_PER_THREAD) as u64,
        "every concurrent frame must take the GPU path"
    );
    assert_eq!(
        gpu.staging_buffer_allocations(),
        2,
        "two sizes need exactly two buffers, however the threads interleave"
    );
    assert_eq!(gpu.staging_buffers_cached(), 2);
}

#[test]
fn renderer_remains_send_sync_with_cache() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<WgpuRenderer>();
}

#[test]
fn resize_sequence_matches_software_after_each_change() {
    let Some(gpu) = gpu() else { return; };
    let (a, b, c) = ((96, 54), (64, 64), (120, 40));
    let scene_a = quads(a.0, a.1, RGBY);
    let scene_b = quads(b.0, b.1, CYAN_SET);
    let scene_c = quads(c.0, c.1, MUTED);

    let sequence = [
        ("A", &scene_a, a),
        ("B", &scene_b, b),
        ("A again", &scene_a, a),
        ("C", &scene_c, c),
    ];
    for (label, scene, size) in sequence {
        let out = gpu_render(&gpu, scene, size);
        expect_flat(label, &out, &sw_render(scene, size));
    }
    assert_eq!(
        gpu.staging_buffer_allocations(),
        3,
        "A -> B -> A -> C touches three distinct sizes"
    );
}

#[test]
fn single_submission_reuses_textures_without_mixing_equal_size_uploads() {
    let Some(gpu) = gpu() else { return };
    let sizes = [(128, 72), (72, 128)];
    let mut warm = 0;
    for (round, colors) in [RGBY, CYAN_SET, MUTED].into_iter().enumerate() {
        for (w, h) in sizes {
            let scene = quads(w, h, colors);
            let got = gpu_render(&gpu, &scene, (w, h));
            expect_flat("distinct uploads", &got, &sw_render(&scene, (w, h)));
            assert_eq!(gpu.last_frame_submits_waits(), (1, 1));
        }
        if round == 0 {
            warm = gpu.texture_allocations();
            assert!(warm > 0);
        } else {
            assert_eq!(gpu.texture_allocations(), warm);
        }
    }
    let mut project = project_for(quads(128, 72, RGBY), 128, 72);
    project.smart_zoom.enabled = true;
    project.smart_zoom.scale = 2.0;
    gpu.render_project(&project, 0).unwrap();
    assert_eq!(gpu.last_frame_submits_waits(), (1, 1));
    assert_eq!(gpu.texture_allocations(), warm);
}

#[test]
fn capture_texel_indices_match_software_for_clipped_odd_and_tiny_layers() {
    let Some(gpu) = gpu() else { return };
    let software = sw();
    for (w, h, size) in [
        (1, 1, (17, 23)),
        (31, 19, (1, 1)),
        (158, 94, (79, 47)),
        (193, 107, (83, 61)),
        (17, 37, (101, 75)),
    ] {
        let mut input = Frame::new(w, h);
        for (i, pixel) in input.data.chunks_exact_mut(4).enumerate() {
            pixel.copy_from_slice(&[(i * 73) as u8, (i * 137) as u8, (i * 241) as u8, 255]);
        }
        let frames = HashMap::from([("source".to_owned(), input)]);
        for margin in [0., 7.] {
            let kind = LayerKind::Screen {
                source_id: "source".into(),
            };
            let mut transform = rect(
                -margin,
                -margin,
                size.0 as f32 + margin,
                size.1 as f32 + 2. * margin,
            );
            if margin > 0. {
                transform.crop.left = 0.25;
                transform.corner_radius = 5.;
                transform.opacity = 0.7;
            }
            let scene = slide(
                "#203040",
                vec![Layer::new("id", "screen", kind).with_transform(transform)],
            );
            let expected = software
                .render_canvas(&scene, size, size, false, &frames)
                .unwrap();
            let before = gpu.gpu_frame_count();
            let got = gpu
                .render_canvas(&scene, size, size, false, &frames)
                .unwrap();
            assert_eq!(gpu.gpu_frame_count(), before + 1);
            assert_eq!(gpu.last_frame_submits_waits(), (1, 1));
            expect_flat("capture resize", &got, &expected);
        }
    }
}

#[test]
fn later_upload_cannot_alias_earlier_blur_target() {
    let Some(gpu) = gpu() else { return };
    let mut blurred = card("blur", "#ff0000", rect(8., 8., 32., 32.));
    blurred.transform.blur_radius = 2.;
    // With two radii of padding on each side the blur target is 40x40.
    let solid = card("solid", "#00ff00", rect(48., 4., 40., 40.));
    let scene = slide("#000000", vec![blurred, solid]);
    for _ in 0..2 {
        let got = gpu_render(&gpu, &scene, (96, 48));
        assert_px(&got, 68, 24, [0, 255, 0, 255], 0);
        assert_px(&got, 24, 24, [255, 0, 0, 255], 0);
        assert_eq!(gpu.last_frame_submits_waits(), (1, 1));
    }
}

fn screen(id: &str, transform: Transform) -> Layer {
    let kind = LayerKind::Screen {
        source_id: "source".into(),
    };
    Layer::new(id, id, kind).with_transform(transform)
}

#[test]
fn shared_capture_uses_one_upload_texture_across_layer_transforms() {
    let Some(gpu) = gpu() else { return };
    let size = (128, 96);
    let mut layers = vec![
        screen("a", rect(0., 0., 60., 44.)),
        screen("b", rect(64., 2., 52., 40.)),
        screen("c", rect(4., 48., 48., 46.)),
        screen("d", rect(66., 50., 62., 36.)),
    ];
    layers[1].transform.crop.left = 0.25;
    layers[2].transform.crop.top = 0.2;
    layers[3].transform.crop.right = 0.3;
    let scene = slide("#203040", layers);
    let software = sw();
    let mut frames = HashMap::new();
    for (round, colors) in [RGBY, CYAN_SET, MUTED].into_iter().enumerate() {
        let input = sw_render(&quads(257, 149, colors), (257, 149));
        frames.insert("source".to_owned(), input);
        let expected = software
            .render_canvas(&scene, size, size, false, &frames)
            .unwrap();
        let got = gpu
            .render_canvas(&scene, size, size, false, &frames)
            .unwrap();
        assert_eq!(gpu.gpu_frame_count(), round as u64 + 1);
        assert_bytes_eq("shared capture", &got, &expected);
        assert_eq!(gpu.texture_allocations(), 3, "canvas, spare and one capture");
    }
}

#[test]
fn blurred_capture_uses_layer_axes_in_preparation_pass() {
    let Some(gpu) = gpu() else { return };
    let size = (96, 64);
    let mut transform = rect(9., 7., 73., 49.);
    transform.crop.left = 0.2;
    transform.blur_radius = 3.;
    let scene = slide("#203040", vec![screen("blur", transform)]);
    let input = sw_render(&banded_scene(173, 101), (173, 101));
    let frames = HashMap::from([("source".to_owned(), input)]);
    let expected = sw()
        .render_canvas(&scene, size, size, false, &frames)
        .unwrap();
    let got = gpu
        .render_canvas(&scene, size, size, false, &frames)
        .unwrap();
    assert_eq!(gpu.gpu_frame_count(), 1);
    expect_flat("blurred capture", &got, &expected);
}
