use crate::{renderer::LayerRegion, Frame};
use flat_core::{parse_color, ColorGradePreset, LayerFilter, LayerFilterKind};

fn shift(offset: f32, size: u32) -> u32 {
    ((offset * size as f32).round() as i64).rem_euclid(size as i64) as u32
}

impl LayerRegion {
    // On clipped axes move the sample window, never allocate the offscreen layer.
    // Walking backward gives the source window; walking forward gives the
    // coordinates of each intermediate image (e.g. vignette before a scroll).
    fn transform(&mut self, kind: &LayerFilterKind, w: u32, h: u32, reverse: bool) {
        let translate = |start: u32, size: u32, offset: f32| {
            let dx = shift(offset, size);
            (start + if reverse { size - dx } else { dx }) % size
        };
        match *kind {
            LayerFilterKind::Flip {
                horizontal,
                vertical,
            } => {
                if horizontal {
                    self.x0 = (2 * self.full_w - w - self.x0) % self.full_w;
                }
                if vertical {
                    self.y0 = (2 * self.full_h - h - self.y0) % self.full_h;
                }
            }
            LayerFilterKind::Scroll { offset_x, offset_y } => {
                if w < self.full_w {
                    self.x0 = translate(self.x0, self.full_w, offset_x);
                }
                if h < self.full_h {
                    self.y0 = translate(self.y0, self.full_h, offset_y);
                }
            }
            _ => {}
        }
    }

    pub fn source_window(mut self, filters: &[LayerFilter], w: u32, h: u32) -> Self {
        for f in filters.iter().rev().filter(|f| f.enabled) {
            self.transform(&f.kind, w, h, true);
        }
        self
    }
}

#[cfg(test)]
fn apply(frame: &mut Frame, filters: &[LayerFilter]) {
    apply_region(
        frame,
        filters,
        LayerRegion {
            full_w: frame.width,
            full_h: frame.height,
            x0: 0,
            y0: 0,
        },
    );
}

pub fn apply_region(frame: &mut Frame, filters: &[LayerFilter], region: LayerRegion) {
    apply_with_mattes(frame, filters, region, &[]);
}

pub(crate) fn apply_with_mattes(
    frame: &mut Frame,
    filters: &[LayerFilter],
    mut region: LayerRegion,
    mattes: &[crate::segment::Matte],
) {
    let mut mattes = mattes.iter();
    if frame.data.is_empty() {
        return;
    }
    for filter in filters.iter().filter(|f| f.enabled) {
        region.transform(&filter.kind, frame.width, frame.height, false);
        match &filter.kind {
            LayerFilterKind::BackgroundRemoval { strength, .. } => {
                if *strength > 0.0 {
                    if let Some(matte) = mattes.next() {
                        matte.apply(frame, region);
                    }
                }
            }
            LayerFilterKind::LumaKey {
                luma_min,
                luma_max,
                luma_min_smooth,
                luma_max_smooth,
            } => {
                for p in frame.data.chunks_exact_mut(4) {
                    let y = (luma(p[0] as f32, p[1] as f32, p[2] as f32) / 255.).min(1.);
                    let mask =
                        ramp(y - luma_min, *luma_min_smooth) * ramp(luma_max - y, *luma_max_smooth);
                    p[3] = (p[3] as f32 * mask).round() as u8;
                }
            }
            LayerFilterKind::ColorKey {
                key_color,
                similarity,
                smoothness,
            } => {
                for p in frame.data.chunks_exact_mut(4) {
                    let dr = p[0] as f32 - key_color[0] as f32;
                    let dg = p[1] as f32 - key_color[1] as f32;
                    let db = p[2] as f32 - key_color[2] as f32;
                    let d =
                        ((dr * dr + dg * dg + db * db) / (3. * 255. * 255.)).sqrt() - similarity;
                    p[3] = if d <= 0. {
                        0
                    } else {
                        (p[3] as f32 * ramp(d, *smoothness)).round() as u8
                    };
                }
            }
            LayerFilterKind::ColorGrade { preset, intensity } => {
                let matrix: [[f32; 4]; 3] = match preset {
                    ColorGradePreset::Sepia => [
                        [0.393, 0.769, 0.189, 0.0],
                        [0.349, 0.686, 0.168, 0.0],
                        [0.272, 0.534, 0.131, 0.0],
                    ],
                    ColorGradePreset::Mono => [
                        [0.2126, 0.7152, 0.0722, 0.0],
                        [0.2126, 0.7152, 0.0722, 0.0],
                        [0.2126, 0.7152, 0.0722, 0.0],
                    ],
                    ColorGradePreset::Vintage => [
                        [0.88, 0.08, 0.0, 18.0],
                        [0.04, 0.84, 0.04, 10.0],
                        [0.05, 0.05, 0.7, 20.0],
                    ],
                    ColorGradePreset::Cinema => [
                        [1.12, 0.0, 0.0, -14.0],
                        [0.0, 1.06, 0.0, -5.0],
                        [0.0, 0.0, 1.04, 9.0],
                    ],
                    ColorGradePreset::Warm => [
                        [1.1, 0.0, 0.0, 6.0],
                        [0.0, 1.0, 0.0, 0.0],
                        [0.0, 0.0, 0.88, 0.0],
                    ],
                    ColorGradePreset::Cool => [
                        [0.88, 0.0, 0.0, 0.0],
                        [0.0, 1.0, 0.0, 0.0],
                        [0.0, 0.0, 1.1, 6.0],
                    ],
                };
                for p in frame.data.chunks_exact_mut(4) {
                    let (r, g, b) = (p[0] as f32, p[1] as f32, p[2] as f32);
                    for (c, [x, y, z, bias]) in p.iter_mut().zip(matrix) {
                        let graded = (x * r + y * g + z * b + bias).clamp(0., 255.);
                        *c = (*c as f32 + (graded - *c as f32) * intensity).round() as u8;
                    }
                }
            }
            LayerFilterKind::Scroll { offset_x, offset_y } => {
                let stride = frame.width as usize * 4;
                if frame.height == region.full_h {
                    frame
                        .data
                        .rotate_right(shift(*offset_y, frame.height) as usize * stride);
                }
                if frame.width != region.full_w {
                    continue;
                }
                let dx = shift(*offset_x, frame.width) as usize * 4;
                if dx != 0 {
                    for row in frame.data.chunks_exact_mut(stride) {
                        row.rotate_right(dx);
                    }
                }
            }
            LayerFilterKind::Vignette { strength, softness } => {
                let w = frame.width as usize;
                for (i, p) in frame.data.chunks_exact_mut(4).enumerate() {
                    let x = (2. * ((region.x0 + (i % w) as u32) % region.full_w) as f32 + 1.)
                        / region.full_w as f32
                        - 1.;
                    let y = (2. * ((region.y0 + (i / w) as u32) % region.full_h) as f32 + 1.)
                        / region.full_h as f32
                        - 1.;
                    let gain =
                        1. - strength * ramp((x * x + y * y).sqrt() - (1. - softness), *softness);
                    for c in &mut p[..3] {
                        *c = (*c as f32 * gain).round() as u8;
                    }
                }
            }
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

fn ramp(distance: f32, width: f32) -> f32 {
    if distance < 0. {
        return 0.;
    }
    if distance >= width {
        return 1.;
    }
    let t = distance / width;
    t * t * (3. - 2. * t)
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
    #[test]
    fn privacy_card_ignores_luma_and_rgb_keys() {
        let mut mask = Layer::new(
            "mask",
            "Mask",
            LayerKind::ColorCard {
                color: "#000000".into(),
            },
        )
        .with_transform(Transform::new(0., 0., 4., 4.));
        mask.group_id = Some(PRIVACY_GROUP.into());
        mask.filters = vec![
            filter(LumaKey {
                luma_min: 0.5,
                luma_max: 1.,
                luma_min_smooth: 0.,
                luma_max_smooth: 0.,
            }),
            filter(ColorKey {
                key_color: [0; 3],
                similarity: 0.,
                smoothness: 0.,
            }),
        ];
        let mut slide = Slide::new("s", "S").with_layers(vec![mask]);
        slide.background = "#ff0000".into();
        let frame = SoftwareRenderer::new().render_slide(&slide, 4, 4).unwrap();
        assert_eq!(frame.pixel(1, 1), Some([0, 0, 0, 255]));
    }

    fn render_red_foreground(capture: Frame, mut filters: Vec<LayerFilter>) -> Frame {
        use crate::segment::{SegmentError, SegmentInput, Segmenter};

        struct RedForeground;
        impl Segmenter for RedForeground {
            fn name(&self) -> &str {
                "red-foreground"
            }

            fn segment(
                &self,
                input: SegmentInput<'_>,
                matte: &mut [u8],
            ) -> Result<(), SegmentError> {
                for (pixel, alpha) in input.rgba.chunks_exact(4).zip(matte) {
                    *alpha = if pixel[0] > pixel[1] { 255 } else { 0 };
                }
                Ok(())
            }
        }

        let mut layer = Layer::new(
            "cam",
            "Camera",
            LayerKind::Camera {
                device_id: "dev".into(),
            },
        )
        .with_transform(Transform::new(0., 0., 8., 2.));
        filters.push(filter(BackgroundRemoval {
            mode: flat_core::BackgroundMode::Transparent,
            strength: 1.,
            edge_feather: 0.,
            temporal_smoothing: 0.,
            background_blur: 0.5,
            background_color: "#00ff00".into(),
        }));
        layer.filters = filters;
        let mut slide = Slide::new("s", "S").with_layers(vec![layer]);
        slide.background = "#00000000".into();
        SoftwareRenderer::new()
            .with_segmenter(std::sync::Arc::new(RedForeground))
            .render_canvas(
                &slide,
                (8, 2),
                (8, 2),
                false,
                &[("dev".into(), capture)].into(),
            )
            .unwrap()
    }

    #[test]
    fn scroll_followed_by_background_removal_aligns_full_width_matte() {
        let red = [200, 10, 10, 255];
        let row = [[red; 4], [[10, 200, 10, 255]; 4]].concat();
        let capture = Frame::from_rgba(8, 2, row.as_flattened().repeat(2)).unwrap();
        let output = render_red_foreground(
            capture,
            vec![filter(Scroll {
                offset_x: 0.25,
                offset_y: 0.,
            })],
        );
        for y in 0..2 {
            for x in 0..8 {
                let pixel = output.pixel(x, y).unwrap();
                if (2..6).contains(&x) {
                    assert_eq!(pixel, red, "({x}, {y})");
                } else {
                    assert_eq!(pixel[3], 0, "({x}, {y})");
                }
            }
        }
    }

    #[test]
    fn scroll_and_flip_before_background_removal_aligns_matte() {
        let red = [200, 10, 10, 255];
        let mut pixels = [[10, 200, 10, 255]; 16];
        pixels[..4].fill(red);
        let capture = Frame::from_rgba(8, 2, pixels.as_flattened().to_vec()).unwrap();
        let output = render_red_foreground(
            capture,
            vec![
                filter(Scroll {
                    offset_x: 0.,
                    offset_y: 0.5,
                }),
                filter(Flip {
                    horizontal: true,
                    vertical: false,
                }),
            ],
        );
        for y in 0..2 {
            for x in 0..8 {
                let pixel = output.pixel(x, y).unwrap();
                if y == 1 && x >= 4 {
                    assert_eq!(pixel, red, "({x}, {y})");
                } else {
                    assert_eq!(pixel[3], 0, "({x}, {y})");
                }
            }
        }
    }

    #[test]
    fn clipped_scroll_and_vignette_match_full_render() {
        let mut layer = Layer::new(
            "cam",
            "Camera",
            LayerKind::Camera {
                device_id: "dev".into(),
            },
        )
        .with_transform(Transform::new(0., 0., 6., 4.));
        layer.filters = vec![
            filter(Vignette {
                strength: 0.7,
                softness: 0.8,
            }),
            filter(Scroll {
                offset_x: -0.5,
                offset_y: 0.5,
            }),
            filter(Flip {
                horizontal: true,
                vertical: false,
            }),
            filter(Vignette {
                strength: 0.4,
                softness: 0.5,
            }),
        ];
        let mut slide = Slide::new("s", "S").with_layers(vec![layer]);
        let capture =
            Frame::from_rgba(6, 4, (0..24).flat_map(|x| [x * 10, 64, 32, 255]).collect()).unwrap();
        let captures = [("dev".into(), capture)].into();
        let render = |slide: &Slide, size| {
            SoftwareRenderer::new()
                .render_canvas(slide, size, size, false, &captures)
                .unwrap()
        };
        let full = render(&slide, (6, 4));
        slide.layers[0].transform.x = -1.;
        slide.layers[0].transform.y = -1.;
        let clipped = render(&slide, (4, 3));
        for x in 0..4 {
            for y in 0..3 {
                assert_eq!(clipped.pixel(x, y), full.pixel(x + 1, y + 1));
            }
        }
    }

    #[test]
    fn luma_key_softens_both_edges_and_preserves_source_alpha() {
        let mut frame = Frame::from_rgba(
            5,
            1,
            [0, 64, 128, 191, 255]
                .into_iter()
                .flat_map(|x| [x, x, x, 180])
                .collect(),
        )
        .unwrap();
        apply(
            &mut frame,
            &[filter(LumaKey {
                luma_min: 0.2,
                luma_max: 0.8,
                luma_min_smooth: 0.1,
                luma_max_smooth: 0.1,
            })],
        );
        assert_eq!(
            frame
                .data
                .iter()
                .skip(3)
                .step_by(4)
                .copied()
                .collect::<Vec<_>>(),
            [0, 93, 180, 93, 0]
        );
    }

    #[test]
    fn color_key_uses_rgb_distance() {
        let mut frame = Frame::from_rgba(
            3,
            1,
            vec![0, 0, 0, 100, 51, 51, 51, 100, 255, 255, 255, 100],
        )
        .unwrap();
        apply(
            &mut frame,
            &[filter(ColorKey {
                key_color: [0; 3],
                similarity: 0.1,
                smoothness: 0.2,
            })],
        );
        assert_eq!([frame.data[3], frame.data[7], frame.data[11]], [0, 50, 100]);
    }

    #[test]
    fn grade_blends_with_original() {
        let mut frame = Frame::filled(1, 1, [255, 0, 0, 77]);
        apply(
            &mut frame,
            &[filter(ColorGrade {
                preset: ColorGradePreset::Mono,
                intensity: 0.5,
            })],
        );
        assert_eq!(frame.data, [155, 27, 27, 77]);
    }

    #[test]
    fn scroll_wraps_both_axes_including_alpha() {
        let mut frame = Frame::from_rgba(3, 2, (0..24).collect()).unwrap();
        apply(
            &mut frame,
            &[filter(Scroll {
                offset_x: -0.33,
                offset_y: 0.5,
            })],
        );
        assert_eq!(
            &frame.data[..12],
            &[16, 17, 18, 19, 20, 21, 22, 23, 12, 13, 14, 15]
        );
    }

    #[test]
    fn vignette_darkens_edges_only() {
        let mut frame = Frame::filled(5, 5, [100, 100, 100, 80]);
        apply(
            &mut frame,
            &[filter(Vignette {
                strength: 1.,
                softness: 0.4,
            })],
        );
        assert_eq!(frame.pixel(0, 0), Some([0, 0, 0, 80]));
        assert_eq!(frame.pixel(2, 0), Some([50, 50, 50, 80]));
        assert_eq!(frame.pixel(2, 2), Some([100, 100, 100, 80]));
    }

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
