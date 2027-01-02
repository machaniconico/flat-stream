use flat_core::{Layer, LayerKind, Slide, Transform};
use flat_render::{browser_premultiplied_to_frame, Frame, SoftwareRenderer, WgpuRenderer};
use std::collections::HashMap;

fn browser(id: &str, size: (u32, u32), z_index: i32) -> Layer {
    Layer::new(
        id,
        id,
        LayerKind::Browser {
            url: String::new(),
            css: String::new(),
            width: size.0,
            height: size.1,
            fps: 30,
            local_html: false,
            shutdown_when_hidden: false,
            refresh_on_activate: false,
            audio_routing: Default::default(),
        },
    )
    .with_transform(Transform {
        width: size.0 as f32,
        height: size.1 as f32,
        z_index,
        ..Default::default()
    })
}

#[test]
#[ignore = "requires a hardware wgpu adapter"]
fn browser_wgpu_alpha_matches_software_without_fallback() {
    let gpu = WgpuRenderer::try_new().expect("hardware adapter required");
    eprintln!("{:?}", gpu.adapter_info());
    assert_ne!(
        gpu.adapter_info().device_type,
        flat_render::GpuDeviceType::Cpu
    );
    let cpu = SoftwareRenderer::new();
    for size in [(96, 64), (64, 96)] {
        for (source, lower_alpha, opacity, radius) in [
            ([0, 0, 0, 0], 255, 1., 0.),
            ([0, 0, 0, 0], 0, 1., 0.),
            ([128, 0, 0, 128], 255, 1., 0.),
            ([128, 0, 0, 128], 255, 0.5, 0.),
            ([128, 0, 0, 128], 128, 1., 0.),
            ([255, 0, 0, 255], 255, 1., 0.),
            ([128, 0, 0, 128], 0, 1., 10.),
            ([128, 0, 0, 128], 255, 0.5, 10.),
        ] {
            let mut slide = Slide::new("s", "Browser");
            slide.background = "#0c172200".into();
            let mut frames = HashMap::new();
            if lower_alpha != 0 {
                slide.layers.push(browser("lower", size, 0));
                frames.insert(
                    "lower".into(),
                    Frame::filled(size.0, size.1, [0, 0, 255, lower_alpha]),
                );
            }
            let mut top = browser("top", size, 1);
            top.transform.opacity = opacity;
            top.transform.corner_radius = radius;
            slide.layers.push(top);
            frames.insert(
                "top".into(),
                browser_premultiplied_to_frame(1, 1, source.to_vec()).unwrap(),
            );
            let expected = cpu
                .render_canvas(&slide, size, size, false, &frames)
                .unwrap();
            let before = gpu.gpu_frame_count();
            let actual = gpu
                .render_canvas(&slide, size, size, false, &frames)
                .unwrap();
            assert_eq!(gpu.gpu_frame_count(), before + 1);
            assert_eq!(actual.data.len(), expected.data.len());
            let tolerance = u8::from(source[3] != 0);
            for (i, (a, b)) in actual.data.iter().zip(expected.data).enumerate() {
                assert!(
                    a.abs_diff(b) <= tolerance,
                    "byte {i} on {size:?} expected {b}, got {a}"
                );
            }
        }
    }
}
