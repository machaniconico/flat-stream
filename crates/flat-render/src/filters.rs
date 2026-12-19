use crate::Frame;
use flat_core::{parse_color, LayerFilter, LayerFilterKind};

pub fn flips(filters: &[LayerFilter]) -> (bool, bool) {
    let (mut x, mut y) = (false, false);
    for filter in filters.iter().filter(|f| f.enabled) {
        if let LayerFilterKind::Flip {
            horizontal,
            vertical,
        } = filter.kind
        {
            x ^= horizontal;
            y ^= vertical;
        }
    }
    (x, y)
}

pub fn apply(frame: &mut Frame, filters: &[LayerFilter]) {
    for filter in filters.iter().filter(|f| f.enabled) {
        match &filter.kind {
            LayerFilterKind::ChromaKey {
                key_color,
                similarity,
                smoothness,
                spill,
            } => {
                let key = chroma(&parse_color(key_color));
                for p in frame.data.chunks_exact_mut(4) {
                    let (y, cb, cr) = chroma(p);
                    let d = ((cb - key.1).powi(2) + (cr - key.2).powi(2)).sqrt() - similarity;
                    if d <= 0.0 {
                        p[3] = 0;
                        continue;
                    }
                    if d < *smoothness {
                        let t = d / smoothness;
                        p[3] = (p[3] as f32 * t * t * (3.0 - 2.0 * t)).round() as u8;
                    }
                    if d < *spill {
                        for c in &mut p[..3] {
                            *c = (y + (*c as f32 - y) * d / spill).round() as u8;
                        }
                    }
                }
            }
            LayerFilterKind::ColorCorrection {
                brightness,
                contrast,
                saturation,
                gamma,
            } => {
                // Gamma and affine correction need only 256 evaluations per layer.
                let lut: [f32; 256] = std::array::from_fn(|i| {
                    ((i as f32 / 255.0).powf(1.0 / gamma) - 0.5) * (1.0 + contrast)
                        + 0.5
                        + brightness
                });
                for p in frame.data.chunks_exact_mut(4) {
                    let y = luma(lut[p[0] as usize], lut[p[1] as usize], lut[p[2] as usize]);
                    for c in &mut p[..3] {
                        let v = lut[*c as usize];
                        *c = ((v + (v - y) * saturation) * 255.0).round() as u8;
                    }
                }
            }
            LayerFilterKind::Sharpen { amount } => sharpen(frame, *amount),
            LayerFilterKind::Flip {
                horizontal,
                vertical,
            } => {
                let w = frame.width as usize;
                let h = frame.height as usize;
                for i in 0..w * h {
                    let x = if *horizontal { w - 1 - i % w } else { i % w };
                    let y = if *vertical { h - 1 - i / w } else { i / w };
                    let j = y * w + x;
                    if j > i {
                        for c in 0..4 {
                            frame.data.swap(i * 4 + c, j * 4 + c);
                        }
                    }
                }
            }
        }
    }
}

fn luma(r: f32, g: f32, b: f32) -> f32 {
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

// Rec.709 Cb/Cr in [-0.5, 0.5]. The neutral offset cancels in the distance.
fn chroma(p: &[u8]) -> (f32, f32, f32) {
    let (r, g, b) = (p[0] as f32, p[1] as f32, p[2] as f32);
    let y = luma(r, g, b);
    (y, (b - y) / (255.0 * 1.8556), (r - y) / (255.0 * 1.5748))
}

fn sharpen(frame: &mut Frame, amount: f32) {
    if amount == 0.0 {
        return;
    }
    let w = frame.width as usize;
    let stride = w * 4;
    let src = frame.data.clone();
    for (i, p) in frame.data.chunks_exact_mut(4).enumerate() {
        let center = i * 4;
        let left = if i % w == 0 { center } else { center - 4 };
        let right = if i % w == w - 1 { center } else { center + 4 };
        let up = if center < stride {
            center
        } else {
            center - stride
        };
        let down = if center + stride >= src.len() {
            center
        } else {
            center + stride
        };
        for c in 0..3 {
            let v = p[c] as f32;
            let edge = 4.0 * v
                - src[left + c] as f32
                - src[right + c] as f32
                - src[up + c] as f32
                - src[down + c] as f32;
            p[c] = (v + amount * edge).round() as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Renderer, SoftwareRenderer};
    use flat_core::{Layer, LayerKind, Slide, Transform, PRIVACY_GROUP};
    use LayerFilterKind::*;

    fn filter(kind: LayerFilterKind) -> LayerFilter {
        LayerFilter {
            id: "test".into(),
            enabled: true,
            kind,
        }
    }

    fn key() -> LayerFilter {
        filter(ChromaKey {
            key_color: "#00b140".into(),
            similarity: 0.35,
            smoothness: 0.1,
            spill: 0.2,
        })
    }

    #[test]
    fn key_removes_green_preserves_primary_colors_and_softens_edges() {
        let mut f =
            Frame::from_rgba(3, 1, vec![0, 255, 0, 255, 255, 0, 0, 200, 0, 0, 255, 255]).unwrap();
        apply(&mut f, &[key()]);
        assert_eq!(f.data[3], 0);
        assert_eq!(&f.data[4..], &[255, 0, 0, 200, 0, 0, 255, 255]);
        let mut edge = Frame::filled(1, 1, [0, 150, 64, 180]);
        apply(
            &mut edge,
            &[filter(ChromaKey {
                key_color: "#00b140".into(),
                similarity: 0.0,
                smoothness: 0.2,
                spill: 0.2,
            })],
        );
        assert!((1..180).contains(&edge.data[3]));
        assert!(edge.data[0] > 0 && edge.data[1] < 150);
    }

    #[test]
    fn correction_controls_preserve_alpha() {
        let corrected = |brightness, contrast, saturation, gamma| {
            let mut f = Frame::filled(1, 1, [64, 0, 255, 91]);
            apply(
                &mut f,
                &[filter(ColorCorrection {
                    brightness,
                    contrast,
                    saturation,
                    gamma,
                })],
            );
            f.data
        };
        assert_eq!(corrected(0.2, 0., 0., 1.), [115, 51, 255, 91]);
        assert_eq!(corrected(0., -1., 0., 1.), [128, 128, 128, 91]);
        assert_eq!(corrected(0., 0., -1., 1.), [32, 32, 32, 91]);
        assert_eq!(corrected(0., 0., 0., 2.), [128, 0, 255, 91]);
    }

    #[test]
    fn sharpen_uses_original_neighbors_and_keeps_alpha() {
        let mut f = Frame::from_rgba(
            3,
            1,
            vec![80, 80, 80, 11, 120, 120, 120, 22, 120, 120, 120, 33],
        )
        .unwrap();
        apply(&mut f, &[filter(Sharpen { amount: 0.5 })]);
        assert_eq!(
            f.data,
            [60, 60, 60, 11, 140, 140, 140, 22, 120, 120, 120, 33]
        );
    }

    #[test]
    fn flip_axes_and_disabled_filters() {
        let original = Frame::from_rgba(
            2,
            2,
            vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16],
        )
        .unwrap();
        for (horizontal, vertical, first) in [(true, false, 5), (false, true, 9), (true, true, 13)]
        {
            let mut f = original.clone();
            let mut flip = filter(Flip {
                horizontal,
                vertical,
            });
            apply(&mut f, std::slice::from_ref(&flip));
            assert_eq!(&f.data[..4], &[first, first + 1, first + 2, first + 3]);
            apply(&mut f, std::slice::from_ref(&flip));
            assert_eq!(f, original);
            flip.enabled = false;
            apply(&mut f, &[flip]);
            assert_eq!(f, original);
        }
    }

    #[test]
    fn ordered_filters_run_before_compositing_and_cannot_key_out_privacy() {
        let mut layer = Layer::new(
            "card",
            "Card",
            LayerKind::ColorCard {
                color: "#00b140".into(),
            },
        )
        .with_transform(Transform::new(0., 0., 4., 4.));
        layer.filters = vec![
            filter(ChromaKey {
                key_color: "#00b140".into(),
                similarity: 0.1,
                smoothness: 0.1,
                spill: 0.2,
            }),
            filter(ColorCorrection {
                brightness: 0.,
                contrast: 0.,
                saturation: -1.,
                gamma: 1.,
            }),
        ];
        let mut slide = Slide::new("s", "S").with_layers(vec![layer]);
        slide.background = "#ff0000".into();
        let pixel = |s: &Slide| {
            SoftwareRenderer::new()
                .render_slide(s, 4, 4)
                .unwrap()
                .pixel(1, 1)
                .unwrap()
        };
        assert_eq!(pixel(&slide), [255, 0, 0, 255]);
        slide.layers[0].filters.reverse();
        assert_eq!(pixel(&slide), [131, 131, 131, 255]);
        slide.layers[0].filters.reverse();
        slide.layers[0].group_id = Some(PRIVACY_GROUP.into());
        assert_eq!(pixel(&slide), [0, 177, 64, 255]);

        slide.layers[0].group_id = None;
        slide.layers[0].transform.blur_radius = 1.;
        let blurred = pixel(&slide);
        slide.layers[0].filters.clear();
        assert_eq!(blurred, pixel(&slide));
    }

    #[test]
    fn clipped_capture_flips_about_the_full_layer_center() {
        let mut layer = Layer::new(
            "cam",
            "Camera",
            LayerKind::Camera {
                device_id: "dev".into(),
            },
        )
        .with_transform(Transform::new(-2., 0., 4., 1.));
        layer.filters.push(filter(Flip {
            horizontal: true,
            vertical: false,
        }));
        let slide = Slide::new("s", "S").with_layers(vec![layer]);
        let capture = Frame::from_rgba(
            4,
            1,
            vec![10, 0, 0, 255, 20, 0, 0, 255, 30, 0, 0, 255, 40, 0, 0, 255],
        )
        .unwrap();
        let output = SoftwareRenderer::new()
            .render_canvas(
                &slide,
                (2, 1),
                (2, 1),
                false,
                &[("dev".into(), capture)].into(),
            )
            .unwrap();
        assert_eq!(output.data, [20, 0, 0, 255, 10, 0, 0, 255]);
    }
}
