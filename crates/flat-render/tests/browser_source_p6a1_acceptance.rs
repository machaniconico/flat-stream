use std::collections::HashMap;

use flat_core::{BrowserAudioRouting, Layer, LayerKind, Slide, Transform};
use flat_render::{Frame, RenderStyle, SoftwareRenderer};

#[test]
fn browser_card_ignores_url_and_url_keyed_frames() {
    const SIZE: (u32, u32) = (192, 108);
    const URL: &str = "https://source-label.example/PRIVATE_PATH?q=v#f";
    const ID: &str = "browser-layer";
    let scene = |url: &str, local_html, css: &str, fps| {
        let layer = Layer::new(ID, "Browser layer", LayerKind::Browser {
            url: url.into(), width: SIZE.0, height: SIZE.1, css: css.into(), fps,
            shutdown_when_hidden: false, refresh_on_activate: false,
            audio_routing: BrowserAudioRouting::Disabled, local_html,
        }).with_transform(Transform { width: SIZE.0 as f32, height: SIZE.1 as f32, ..Transform::default() });
        let mut slide = Slide::new("scene", "Scene");
        slide.layers.push(layer);
        slide
    };
    let renderer = SoftwareRenderer::with_style(RenderStyle { drop_shadow: false, ..RenderStyle::default() });
    let render = |slide: &Slide, frames: &HashMap<String, Frame>| {
        let frame = renderer.render_canvas(slide, SIZE, SIZE, false, frames);
        (0..SIZE.1).flat_map(|y| (0..SIZE.0).map(move |x| (x, y)))
            .map(|(x, y)| frame.pixel(x, y).unwrap()).collect::<Vec<_>>()
    };

    let first = scene(URL, false, "", 30);
    let empty = HashMap::new();
    let card = render(&first, &empty);
    assert_eq!(card, render(&scene("https://different.example/other", true, "", 30), &empty));
    assert_eq!(card, render(&scene(URL, false, "body{color:red}", 30), &empty));
    assert_ne!(card, render(&scene(URL, false, "", 60), &empty));

    let frames = HashMap::from([
        (URL.to_owned(), Frame::filled(SIZE.0, SIZE.1, [230, 10, 99, 255])),
        ("other-layer".to_owned(), Frame::filled(SIZE.0, SIZE.1, [20, 150, 40, 255])),
    ]);
    assert_eq!(render(&first, &frames), card);

    let mut frames = frames;
    let color = [13, 121, 247, 255];
    frames.insert(ID.to_owned(), Frame::filled(SIZE.0, SIZE.1, color));
    let pixels = render(&first, &frames);
    assert_ne!(pixels, card);
    assert_eq!(pixels[(SIZE.1 / 2 * SIZE.0 + SIZE.0 / 2) as usize], color);
}
