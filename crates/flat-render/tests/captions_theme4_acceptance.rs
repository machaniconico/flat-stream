use flat_core::{CanvasSpec, Layer, LayerKind, Project, Slide, SubtitleStyle, Transform};
use flat_render::{Frame, RenderStyle, Renderer, SoftwareRenderer};

const STYLES: [SubtitleStyle; 4] = [
    SubtitleStyle::Classic,
    SubtitleStyle::Outline,
    SubtitleStyle::Youtube,
    SubtitleStyle::Cinema,
];

fn scene(width: u32, height: u32) -> Project {
    let mut slide = Slide::new("scene", "Subtitle test");
    slide.background = "#e7cea6".into();
    slide.layers.push(
        Layer::new(
            "stripe",
            "Bright stripe",
            LayerKind::ColorCard {
                color: "#9be1ed".into(),
            },
        )
        .with_transform(Transform::new(width as f32 / 2.0, 0.0, 54.0, height as f32)),
    );
    Project {
        canvas_width: width,
        canvas_height: height,
        slides: vec![slide],
        ..Project::default()
    }
}

fn place_caption(project: &mut Project, transform: Transform, text: String) {
    project.slides[0].layers.push(
        Layer::new(
            "subtitle",
            "Subtitle",
            LayerKind::SubtitleOverlay {
                text,
                language: Some("ja".into()),
            },
        )
        .with_transform(Transform {
            z_index: 1,
            ..transform
        }),
    );
}

fn pixel(frame: &Frame, x: u32, y: u32) -> &[u8] {
    let offset = (y * frame.width + x) as usize * 4;
    &frame.data[offset..offset + 4]
}

fn darkened(frame: &Frame, backdrop: &Frame, x: u32, y: u32) -> bool {
    pixel(frame, x, y)[..3]
        .iter()
        .zip(&pixel(backdrop, x, y)[..3])
        .all(|(&actual, &bare)| actual < bare.saturating_sub(35))
}

#[test]
fn captions_theme4_classic_matches_baseline_slide_pixels() {
    let renderer = SoftwareRenderer::new();
    let mut project = scene(320, 180);
    let backdrop = renderer.render_project(&project, 0).unwrap();
    place_caption(
        &mut project,
        Transform::new(24.0, 40.0, 272.0, 100.0),
        "字幕\nCaption".into(),
    );
    project.subtitle_style = SubtitleStyle::Classic;

    let reference = renderer.render_slide(&project.slides[0], 320, 180).unwrap();
    let rendered = renderer.render_project(&project, 0).unwrap();
    assert_ne!(
        reference.data, backdrop.data,
        "the baseline must actually draw the caption"
    );
    assert_eq!((rendered.width, rendered.height), (320, 180));
    assert_eq!(rendered.data, reference.data);
}

#[test]
fn captions_theme4_outline_youtube_and_cinema_produce_distinct_treatments() {
    // Inspect the subtitle treatment's own pixels without the general layer shadow.
    let renderer = SoftwareRenderer::with_style(RenderStyle {
        drop_shadow: false,
        ..RenderStyle::default()
    });
    let mut project = scene(320, 180);
    let backdrop = renderer.render_project(&project, 0).unwrap();
    let (left, top, right, bottom) = (16, 35, 304, 145);
    place_caption(
        &mut project,
        Transform::new(16.0, 35.0, 288.0, 110.0),
        "I\nLong line".into(),
    );

    let [classic, outline, youtube, cinema] = STYLES.map(|style| {
        project.subtitle_style = style;
        renderer.render_project(&project, 0).unwrap()
    });
    let treatments = [&classic, &outline, &youtube, &cinema];
    for (index, frame) in treatments.iter().enumerate() {
        assert_ne!(frame.data, backdrop.data, "style {index} drew nothing");
        for other in &treatments[..index] {
            assert_ne!(
                frame.data, other.data,
                "style {index} duplicates an earlier treatment"
            );
        }
    }

    assert!(darkened(&classic, &backdrop, left, top));
    for y in top..bottom {
        for x in (left..left + 12).chain(right - 12..right) {
            assert_eq!(
                pixel(&outline, x, y),
                pixel(&backdrop, x, y),
                "outline margin ({x}, {y})"
            );
            assert_eq!(
                pixel(&youtube, x, y),
                pixel(&backdrop, x, y),
                "YouTube margin ({x}, {y})"
            );
        }
    }
    let outline_around_glyph = (top + 1..bottom - 1).any(|y| {
        (left + 1..right - 1).any(|x| {
            let rgb = &pixel(&outline, x, y)[..3];
            rgb.iter().all(|channel| *channel >= 245)
                && [(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)]
                    .into_iter()
                    .any(|(nx, ny)| darkened(&outline, &backdrop, nx, ny))
        })
    });
    assert!(
        outline_around_glyph,
        "white glyph edges must border a dark stroke"
    );

    // On several rows of each box the dark fill spans the whole line width.
    // Compare those horizontal spans so glyph-only shadows cannot pass as boxes.
    let row_spans: Vec<_> = (top..bottom)
        .map(|y| {
            let changed = |x| darkened(&youtube, &backdrop, x, y);
            let lo = (left..right).find(|&x| changed(x));
            let hi = (left..right).rfind(|&x| changed(x));
            match (lo, hi) {
                (Some(lo), Some(hi)) if (lo..=hi).all(changed) => hi - lo + 1,
                _ => 0,
            }
        })
        .collect();
    let filled_spans: Vec<_> = row_spans
        .windows(2)
        .filter(|rows| rows[0] >= 4 && rows[0] == rows[1])
        .map(|rows| rows[0])
        .collect();
    let wide = filled_spans.iter().max().unwrap_or(&0);
    assert!(
        *wide >= 20 && filled_spans.iter().any(|span| span * 2 < *wide),
        "expected unequal filled spans: {row_spans:?}"
    );

    assert!((left..right).all(|x| pixel(&cinema, x, top) == pixel(&backdrop, x, top)));
    let band_top = (top..bottom)
        .find(|&y| pixel(&cinema, left, y) != pixel(&backdrop, left, y))
        .unwrap();
    assert!(band_top > top && band_top < bottom - 1);
    assert!((top..band_top)
        .all(|y| (left..right).all(|x| pixel(&cinema, x, y) == pixel(&backdrop, x, y))));
    for x in [left, right - 1] {
        assert!((band_top..bottom).all(|y| darkened(&cinema, &backdrop, x, y)));
        assert_ne!(
            &pixel(&cinema, x, bottom - 1)[..3],
            &[8, 10, 14],
            "band should be translucent"
        );
    }
    assert!((band_top..bottom).any(|y| (left..right).all(|x| darkened(&cinema, &backdrop, x, y))));
}

#[test]
fn captions_theme4_bilingual_styles_clip_within_bounds_in_dual_canvas() {
    let (shadow_x, shadow_y) = (5, 7);
    let renderer = SoftwareRenderer::with_style(RenderStyle {
        drop_shadow: true,
        shadow_offset_x: shadow_x as f32,
        shadow_offset_y: shadow_y as f32,
        shadow_blur: 0,
        ..RenderStyle::default()
    });
    let mut project = scene(320, 320);
    project.dual_canvas.landscape = CanvasSpec {
        width: 320,
        height: 180,
        ..CanvasSpec::default()
    };
    project.dual_canvas.portrait = CanvasSpec {
        width: 180,
        height: 320,
        ..CanvasSpec::default()
    };
    project.dual_canvas.auto_reframe = true;
    let backdrop = renderer.render_dual(&project, 0).unwrap();

    let japanese = "日本語の長い字幕テスト...".repeat(30);
    let english = "A long translated line that cannot fit in the caption overlay. ".repeat(30);
    place_caption(
        &mut project,
        Transform::new(86.0, 92.0, 148.0, 136.0),
        format!("{japanese}\n{english}"),
    );

    for (style_index, style) in STYLES.into_iter().enumerate() {
        project.subtitle_style = style;
        let frames = renderer.render_dual(&project, 0).unwrap();
        // Covering the two canvases from a 320px square uses unit scale and
        // crops 70px off either side of the square on the shorter axis.
        for (frame, bare, dimensions, bounds) in [
            (
                &frames.landscape,
                &backdrop.landscape,
                (320, 180),
                (86, 22, 234, 158),
            ),
            (
                &frames.portrait,
                &backdrop.portrait,
                (180, 320),
                (16, 92, 164, 228),
            ),
        ] {
            assert_eq!((frame.width, frame.height), dimensions);
            assert_ne!(
                frame.data, bare.data,
                "style {style_index} drew nothing at {dimensions:?}"
            );
            let (left, top, right, bottom) = bounds;
            // Glyphs and their strokes are clipped to the card. The unblurred
            // layer shadow may occupy only a translated copy of that rectangle.
            if style_index == 0 {
                assert_ne!(
                    pixel(frame, right, top + shadow_y),
                    pixel(bare, right, top + shadow_y)
                );
            }
            for y in 0..frame.height {
                for x in 0..frame.width {
                    let in_overlay = (left..right).contains(&x) && (top..bottom).contains(&y);
                    let in_shadow = (left + shadow_x..right + shadow_x).contains(&x)
                        && (top + shadow_y..bottom + shadow_y).contains(&y);
                    if !in_overlay && !in_shadow {
                        assert_eq!(pixel(frame, x, y), pixel(bare, x, y),
                            "style {style_index}, canvas {dimensions:?}, pixel ({x}, {y}) escaped {bounds:?}");
                    }
                }
            }
        }
    }
}
