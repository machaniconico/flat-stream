mod browser;
pub use browser::{blend_browser_transition, browser_premultiplied_to_frame};
pub mod compositor;
pub mod segment;
pub mod shader;
pub mod wgpu_renderer;
pub use compositor::*;
pub use shader::*;
pub use wgpu_renderer::*;

mod filters;
mod transitions;
pub mod font;
pub mod frame;
pub mod renderer;

pub use font::{glyph_rows, list_system_font_families, text_height, text_width};
pub use frame::{
    canvas_size_supported, parse_color, Frame, MAX_BLUR_DIM, MAX_BLUR_PIXELS, MAX_BLUR_RADIUS,
    MAX_CANVAS_LONG_SIDE, MAX_CANVAS_SHORT_SIDE,
};
pub use renderer::{
    apply_privacy_blur, apply_smart_zoom, composite_stinger_transition, composite_transition, draw_keystroke_hud, draw_keystroke_hud_at, fit_text_scale, Renderer,
    SoftwareRenderer,
};

use thiserror::Error;

#[derive(Debug, Error)]
pub enum RenderError {
    #[error("slide index {index} out of range (len {len})")]
    SlideOutOfRange { index: usize, len: usize },
    #[error("invalid frame dimensions {width}x{height}")]
    InvalidDimensions { width: u32, height: u32 },
    #[error("invalid frame data: expected {expected} bytes, got {actual}")]
    InvalidFrameData { expected: usize, actual: usize },
    #[error("png encode error: {0}")]
    Png(String),
    #[error("jpeg encode error: {0}")]
    Jpeg(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("gpu error: {0}")]
    Gpu(String),
    #[error("surface error: {0}")]
    Surface(#[from] wgpu::SurfaceError),
}

#[derive(Debug, Clone)]
pub struct RenderStyle {
    pub drop_shadow: bool,
    pub shadow_offset_x: f32,
    pub shadow_offset_y: f32,
    pub shadow_blur: u32,
    pub shadow_color: [u8; 4],
}

impl Default for RenderStyle {
    fn default() -> Self {
        Self {
            drop_shadow: true,
            shadow_offset_x: 5.0,
            shadow_offset_y: 7.0,
            shadow_blur: 4,
            shadow_color: [0, 0, 0, 180],
        }
    }
}

#[derive(Debug, Clone)]
pub struct DualFrames {
    pub landscape: Frame,
    pub portrait: Frame,
}

#[cfg(test)]
mod tests {
    use super::*;
    use flat_core::{
        DualCanvasConfig, Layer, LayerKind, MagicMoveTransition, PresetKind, Project, Slide,
        Transform,
    };

    fn color_slide(id: &str) -> Slide {
        let mut slide = Slide::new(id, id);
        slide.background = "#000000".to_string();
        slide.layers.push(
            Layer::new(
                "card",
                "Card",
                LayerKind::ColorCard {
                    color: "#ff0000".to_string(),
                },
            )
            .with_transform(Transform {
                x: 10.0,
                y: 10.0,
                width: 80.0,
                height: 60.0,
                corner_radius: 20.0,
                z_index: 1,
                ..Transform::default()
            }),
        );
        slide
    }

    #[test]
    fn renderer_dual_16_9_and_9_16() {
        let mut project = Project::new("dual");
        project.canvas_width = 320;
        project.canvas_height = 180;
        project.dual_canvas = DualCanvasConfig {
            landscape: flat_core::CanvasSpec {
                width: 320,
                height: 180,
                fps: 30,
                enabled: true,
            },
            portrait: flat_core::CanvasSpec {
                width: 180,
                height: 320,
                fps: 30,
                enabled: true,
            },
            auto_reframe: true,
        };
        let mut slide = Slide::new("s", "S");
        slide.layers.push(
            Layer::new(
                "card",
                "Card",
                LayerKind::ColorCard {
                    color: "#00ff00".to_string(),
                },
            )
            .with_transform(Transform {
                x: 100.0,
                y: 50.0,
                width: 120.0,
                height: 80.0,
                corner_radius: 16.0,
                ..Transform::default()
            }),
        );
        project.slides.push(slide);
        let renderer = SoftwareRenderer::new();
        let dual = renderer.render_dual(&project, 0).unwrap();
        assert_eq!((dual.landscape.width, dual.landscape.height), (320, 180));
        assert_eq!((dual.portrait.width, dual.portrait.height), (180, 320));
        // Portrait is center-cropped but non-empty.
        assert!(dual.landscape.data.iter().any(|&b| b != 0));
        assert!(dual.portrait.data.iter().any(|&b| b != 0));

        let out_of_range = renderer.render_project(&project, 5);
        assert!(matches!(out_of_range, Err(RenderError::SlideOutOfRange { .. })));
        let invalid = renderer.render_slide(&color_slide("a"), 0, 10);
        assert!(matches!(invalid, Err(RenderError::InvalidDimensions { .. })));
    }

    #[test]
    fn rounded_corner_masks_pixels() {
        let renderer = SoftwareRenderer::with_style(RenderStyle {
            drop_shadow: false,
            ..RenderStyle::default()
        });
        let slide = color_slide("round");
        let frame = renderer.render_slide(&slide, 100, 80).unwrap();
        // Inside rounded rect center is red.
        let center = frame.pixel(50, 40).unwrap();
        assert_eq!(&center[0..3], &[255, 0, 0]);
        // Top-left corner of the layer is masked out -> background black.
        let corner = frame.pixel(10, 10).unwrap();
        assert_eq!(&corner[0..3], &[0, 0, 0]);
        // Pixel just inside the straight edge is red.
        let edge = frame.pixel(50, 11).unwrap();
        assert_eq!(&edge[0..3], &[255, 0, 0]);
    }

    #[test]
    fn alpha_blending_and_opacity() {
        let mut frame = Frame::filled(4, 4, [0, 0, 0, 255]);
        frame.blend_pixel(1, 1, [255, 255, 255, 255], 0.5);
        let px = frame.pixel(1, 1).unwrap();
        assert!((px[0] as i32 - 128).abs() <= 1);
        assert_eq!(px[3], 255);

        let renderer = SoftwareRenderer::with_style(RenderStyle {
            drop_shadow: false,
            ..RenderStyle::default()
        });
        let mut slide = Slide::new("half", "Half");
        slide.background = "#000000".to_string();
        slide.layers.push(
            Layer::new(
                "card",
                "Card",
                LayerKind::ColorCard {
                    color: "#ffffff".to_string(),
                },
            )
            .with_transform(Transform {
                x: 0.0,
                y: 0.0,
                width: 20.0,
                height: 20.0,
                opacity: 0.5,
                ..Transform::default()
            }),
        );
        let frame = renderer.render_slide(&slide, 20, 20).unwrap();
        let px = frame.pixel(10, 10).unwrap();
        assert!((px[0] as i32 - 128).abs() <= 2);
    }

    #[test]
    fn box_and_gaussian_blur_spread_pixels() {
        let mut boxed = Frame::filled(9, 9, [0, 0, 0, 0]);
        boxed.set_pixel(4, 4, [255, 255, 255, 255]);
        boxed.box_blur(1);
        let neighbor = boxed.pixel(3, 4).unwrap();
        assert!(neighbor[3] > 0);
        assert!(neighbor[0] > 0);

        let mut gaussian = Frame::filled(15, 15, [0, 0, 0, 0]);
        gaussian.set_pixel(7, 7, [255, 255, 255, 255]);
        gaussian.gaussian_blur(2);
        let neighbor = gaussian.pixel(6, 7).unwrap();
        assert!(neighbor[3] > 0);

        let mut unchanged = Frame::filled(3, 3, [10, 20, 30, 255]);
        let before = unchanged.clone();
        unchanged.box_blur(0);
        assert_eq!(unchanged, before);
    }

    #[test]
    fn blur_radius_on_layer_smears_edges() {
        let mut slide = Slide::new("blur", "Blur");
        slide.background = "#000000".to_string();
        slide.layers.push(
            Layer::new(
                "card",
                "Card",
                LayerKind::ColorCard {
                    color: "#ffffff".to_string(),
                },
            )
            .with_transform(Transform {
                x: 20.0,
                y: 20.0,
                width: 60.0,
                height: 60.0,
                blur_radius: 8.0,
                ..Transform::default()
            }),
        );
        let renderer = SoftwareRenderer::with_style(RenderStyle {
            drop_shadow: false,
            ..RenderStyle::default()
        });
        let frame = renderer.render_slide(&slide, 100, 100).unwrap();
        let outside = frame.pixel(17, 50).unwrap();
        assert!(outside[0] > 0, "blur should bleed outside the layer bounds: {outside:?}");
    }

    #[test]
    fn text_comment_and_subtitle_render() {
        let mut slide = Slide::new("text", "Text");
        slide.background = "#000000".to_string();
        slide.layers = vec![
            Layer::new(
                "text",
                "Text",
                LayerKind::Text {
                    text: "HELLO 123".to_string(),
                    font_family: None,
                    font_size: 28.0,
                    color: "#ffffff".to_string(),
                },
            )
            .with_transform(Transform {
                x: 4.0,
                y: 4.0,
                width: 200.0,
                height: 60.0,
                z_index: 1,
                ..Transform::default()
            }),
            Layer::new(
                "pin",
                "Pin",
                LayerKind::CommentPin {
                    comment_id: "c1".to_string(),
                    author: "ALICE".to_string(),
                    message: "NICE".to_string(),
                },
            )
            .with_transform(Transform {
                x: 4.0,
                y: 70.0,
                width: 200.0,
                height: 70.0,
                corner_radius: 10.0,
                z_index: 2,
                ..Transform::default()
            }),
            Layer::new(
                "sub",
                "Subtitle",
                LayerKind::SubtitleOverlay {
                    text: "SUBTITLE".to_string(),
                    language: Some("en".to_string()),
                },
            )
            .with_transform(Transform {
                x: 4.0,
                y: 150.0,
                width: 200.0,
                height: 40.0,
                z_index: 3,
                ..Transform::default()
            }),
        ];
        let renderer = SoftwareRenderer::new();
        let frame = renderer.render_slide(&slide, 220, 200).unwrap();
        // Text region contains bright pixels.
        let text_bright = (4..200)
            .flat_map(|x| (4..40).map(move |y| (x, y)))
            .any(|(x, y)| frame.pixel(x, y).unwrap()[0] > 200);
        assert!(text_bright);
        // Subtitle background is dark gray, not pure black.
        let sub_bg = frame.pixel(10, 155).unwrap();
        assert!(sub_bg[0] > 0);
        assert!(frame.pixel(100, 90).is_some());
    }

    #[test]
    fn drop_shadow_draws_around_card() {
        let mut slide = Slide::new("shadow", "Shadow");
        slide.background = "#ffffff".to_string();
        slide.layers.push(
            Layer::new(
                "pin",
                "Pin",
                LayerKind::CommentPin {
                    comment_id: "c".to_string(),
                    author: "A".to_string(),
                    message: "B".to_string(),
                },
            )
            .with_transform(Transform {
                x: 20.0,
                y: 20.0,
                width: 80.0,
                height: 50.0,
                corner_radius: 8.0,
                ..Transform::default()
            }),
        );
        let with_shadow = SoftwareRenderer::with_style(RenderStyle::default())
            .render_slide(&slide, 140, 100)
            .unwrap();
        let no_shadow = SoftwareRenderer::with_style(RenderStyle {
            drop_shadow: false,
            ..RenderStyle::default()
        })
        .render_slide(&slide, 140, 100)
        .unwrap();
        // Shadow offset is to bottom-right, so a pixel right/below the card becomes darker.
        let p_shadow = with_shadow.pixel(102, 72).unwrap();
        let p_plain = no_shadow.pixel(102, 72).unwrap();
        assert!(p_shadow[0] < p_plain[0]);
    }

    #[test]
    fn preset_renders_and_encodes_png_jpeg() {
        let project = Project::from_preset(PresetKind::GameStream);
        let slide = project.slides[0].clone();
        let renderer = SoftwareRenderer::new();
        let frame = renderer.render_slide(&slide, 320, 180).unwrap();
        let png = frame.encode_png().unwrap();
        assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        let jpeg = frame.encode_jpeg(80).unwrap();
        assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
        assert!(jpeg.len() > 100);
        let dir = std::env::temp_dir().join(format!("flat-render-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        frame.save_png(dir.join("preview.png")).unwrap();
        frame.save_jpeg(dir.join("preview.jpg"), 75).unwrap();
        assert_eq!(Frame::decode_still(dir.join("preview.png")).unwrap(), frame);
        let jpeg = Frame::decode_still(dir.join("preview.jpg")).unwrap();
        assert_eq!((jpeg.width, jpeg.height), (frame.width, frame.height));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cover_resize_makes_portrait_frame() {
        let frame = Frame::filled(320, 180, [255, 0, 0, 255]);
        let portrait = frame.cover_resize(90, 160);
        assert_eq!((portrait.width, portrait.height), (90, 160));
        assert_eq!(portrait.pixel(45, 80).unwrap(), [255, 0, 0, 255]);
    }

    #[test]
    fn magic_move_mid_frame_renders() {
        let from = color_slide("a");
        let mut to = color_slide("b");
        to.transition = MagicMoveTransition::new(500, flat_core::Easing::Linear);
        to.layers[0].transform.x = 50.0;
        let mid = flat_core::interpolate_slides(&from, &to, 0.5);
        let renderer = SoftwareRenderer::with_style(RenderStyle {
            drop_shadow: false,
            ..RenderStyle::default()
        });
        let frame = renderer.render_slide(&mid, 140, 100).unwrap();
        let px = frame.pixel(60, 40).unwrap();
        assert_eq!(&px[0..3], &[255, 0, 0]);
    }

    #[test]
    fn privacy_union_wider_than_coord_limit_covers_moving_secret() {
        // 秘密と目隠しを共に x=-999900 / width=1000000 -> x=200 / width=100 で 50% 補間。
        // union 幅 1000200 を描画時に 1000000 へ切り詰めると秘密の右端 100..200 が赤く見える
        let layer = |id: &str, color: &str, privacy: bool, x: f32, width: f32| {
            let mut layer = Layer::new(id, id, LayerKind::ColorCard { color: color.to_string() })
                .with_transform(Transform { x, y: 0.0, width, height: 100.0, ..Transform::default() });
            if privacy {
                layer.group_id = Some(flat_core::PRIVACY_GROUP.to_string());
            }
            layer
        };
        let mut from = Slide::new("a", "A");
        from.background = "#ffffff".to_string();
        from.layers = vec![
            layer("secret", "#ff0000", false, -999_900.0, 1_000_000.0),
            layer("mask", "#262d3a", true, -999_900.0, 1_000_000.0),
        ];
        let mut to = from.clone();
        to.id = "b".to_string();
        to.transition = MagicMoveTransition::new(1000, flat_core::Easing::Linear);
        to.layers = vec![
            layer("secret", "#ff0000", false, 200.0, 100.0),
            layer("mask", "#262d3a", true, 200.0, 100.0),
        ];
        let mut mid = flat_core::interpolate_slides(&from, &to, 0.5);
        // union(元の ID)だけで覆えることを確かめる(両端の 2 枚は外す)
        mid.layers.retain(|l| !l.id.starts_with("magic-"));
        let renderer = SoftwareRenderer::with_style(RenderStyle {
            drop_shadow: false,
            ..RenderStyle::default()
        });
        let frame = renderer.render_slide(&mid, 400, 100).unwrap();
        for x in [50, 120, 150, 195] {
            assert_eq!(&frame.pixel(x, 50).unwrap()[0..3], &[0x26, 0x2d, 0x3a], "x={x}");
        }
    }

    #[test]
    fn invalid_frame_data_rejected() {
        let err = Frame::from_rgba(2, 2, vec![0; 3]);
        assert!(matches!(err, Err(RenderError::InvalidFrameData { .. })));
    }

    fn privacy_mask_slide(transform: Transform) -> Slide {
        let mut slide = Slide::new("mask", "Mask");
        slide.background = "#ffffff".to_string();
        let mut mask = Layer::new(
            "mask",
            "Mask",
            LayerKind::ColorCard {
                color: "#262d3a".to_string(),
            },
        )
        .with_transform(transform);
        mask.group_id = Some(flat_core::PRIVACY_GROUP.to_string());
        slide.layers.push(mask);
        slide
    }

    #[test]
    fn huge_offscreen_privacy_mask_still_covers_visible_area() {
        const MASK: [u8; 4] = [0x26, 0x2d, 0x3a, 255];
        let (cw, ch) = (192u32, 108u32);
        let renderer = SoftwareRenderer::new();
        // x+width = 2000 なので可視範囲(キャンバス全面)を覆う。旧実装は幅 16384 にクランプして消えていた
        let base = Transform {
            x: -20_000.0,
            y: 0.0,
            width: 22_000.0,
            height: ch as f32,
            ..Transform::default()
        };
        let frame = renderer
            .render_slide(&privacy_mask_slide(base), cw, ch)
            .unwrap();
        for y in 0..ch as i32 {
            for x in 0..cw as i32 {
                assert_eq!(frame.pixel(x, y).unwrap(), MASK, "opaque mask at ({x},{y})");
            }
        }

        // ぼかし付きでも、レイヤー端(上下)から離れた画素は目隠し色で覆われる
        let blurred = Transform {
            blur_radius: 8.0,
            ..base
        };
        let frame = renderer
            .render_slide(&privacy_mask_slide(blurred), cw, ch)
            .unwrap();
        for y in 16..ch as i32 - 16 {
            for x in 0..cw as i32 {
                assert_eq!(frame.pixel(x, y).unwrap(), MASK, "blurred mask at ({x},{y})");
            }
        }
    }

    #[test]
    fn max_size_blurred_layer_renders_quickly_within_canvas() {
        const RED: [u8; 4] = [255, 0, 0, 255];
        let mut slide = Slide::new("big", "Big");
        slide.background = "#000000".to_string();
        slide.layers.push(
            Layer::new(
                "big",
                "Big",
                LayerKind::ColorCard {
                    color: "#ff0000".to_string(),
                },
            )
            .with_transform(Transform {
                width: 16_384.0,
                height: 16_384.0,
                blur_radius: 2.0,
                ..Transform::default()
            }),
        );
        let renderer = SoftwareRenderer::new();
        let started = std::time::Instant::now();
        // 旧実装は 16384x16384 の f32 バッファを 3 本(12GiB 超)確保していた
        let frame = renderer.render_slide(&slide, 192, 108).unwrap();
        let elapsed = started.elapsed();
        assert!(elapsed < std::time::Duration::from_secs(3), "took {elapsed:?}");
        // レイヤー左上の端(ぼかしで透ける)を除き、キャンバス内はレイヤー色で覆われる
        for y in 4..108 {
            for x in 4..192 {
                assert_eq!(frame.pixel(x, y).unwrap(), RED, "pixel ({x},{y})");
            }
        }
        assert_ne!(frame.pixel(0, 0).unwrap(), RED, "blurred edge stays soft");
    }

    #[test]
    fn far_left_huge_mask_covers_whole_reframed_output() {
        const MASK: [u8; 4] = [0x26, 0x2d, 0x3a, 255];
        // 元キャンバス 1x1 → 出力 1920x1080(auto_reframe = cover)。scale = 1920 なので
        // 目隠しの左端は -1.152e9、右端は 1920 になり、出力全面を覆う。
        // 旧実装は幅を 2^30 に先にクランプしたため右端が -7.8e7 付近にずれ、何も描かれなかった
        let slide = privacy_mask_slide(Transform {
            x: -600_000.0,
            y: 0.0,
            width: 600_001.0,
            height: 1.0,
            ..Transform::default()
        });
        let renderer = SoftwareRenderer::new();
        let frame = renderer
            .render_canvas(&slide, (1, 1), (1920, 1080), true, &std::collections::HashMap::new())
            .unwrap();
        assert_eq!((frame.width, frame.height), (1920, 1080));
        for y in 0..1080 {
            for x in 0..1920 {
                assert_eq!(frame.pixel(x, y).unwrap(), MASK, "pixel ({x},{y})");
            }
        }
    }

    #[test]
    fn crop_on_huge_offscreen_mask_uses_original_rect() {
        const MASK: [u8; 4] = [0x26, 0x2d, 0x3a, 255];
        // 元キャンバス 1x1 → 出力 1920x1080(cover)。scale = 1920, offset_y = -420 なので
        // 元の矩形は x: -1.152e9 .. 1.92e8、y: -420 .. 1500。
        // crop.left = 0.8 は元の幅 1.344e9 の 0.8 = 1.0752e9 なので可視の左端は -7.68e7 で、出力全面を覆う。
        // 旧実装はクリップ後の幅(左端を LAYER_GUARD で切った幅)に掛けたため、左端が +4.6e7 付近へずれ全面が素通しだった
        let slide = privacy_mask_slide(Transform {
            x: -600_000.0,
            y: 0.0,
            width: 700_000.0,
            height: 1.0,
            crop: flat_core::CropRect {
                left: 0.8,
                ..Default::default()
            },
            ..Transform::default()
        });
        let renderer = SoftwareRenderer::new();
        let frame = renderer
            .render_canvas(&slide, (1, 1), (1920, 1080), true, &std::collections::HashMap::new())
            .unwrap();
        assert_eq!((frame.width, frame.height), (1920, 1080));
        for y in 0..1080 {
            for x in 0..1920 {
                assert_eq!(frame.pixel(x, y).unwrap(), MASK, "pixel ({x},{y})");
            }
        }
    }

    #[test]
    fn oversized_output_canvas_is_rejected_without_allocation() {
        let renderer = SoftwareRenderer::new();
        let slide = color_slide("a");
        for (w, h) in [(7681, 100), (100, 7681), (4321, 4321), (16_384, 16_384)] {
            let result = renderer.render_slide(&slide, w, h);
            assert!(
                matches!(result, Err(RenderError::InvalidDimensions { .. })),
                "{w}x{h} must be rejected"
            );
        }
        let mut project = Project::new("big");
        project.canvas_width = 16_384;
        project.canvas_height = 16_384;
        project.dual_canvas.landscape.width = 16_384;
        project.dual_canvas.landscape.height = 16_384;
        project.slides.push(slide.clone());
        assert!(matches!(
            renderer.render_project(&project, 0),
            Err(RenderError::InvalidDimensions { .. })
        ));
        assert!(matches!(
            renderer.render_dual(&project, 0),
            Err(RenderError::InvalidDimensions { .. })
        ));
        // 上限ちょうど(縦向きを含む)は通る
        assert!(renderer.render_slide(&slide, 1, 7680).is_ok());
        assert!(renderer.render_slide(&slide, 7680, 1).is_ok());
    }
}
