use crate::WidgetSnapshot;
use flat_core::{WidgetKind, format_widget_clock};
use crate::font::text_width;
use crate::frame::{canvas_size_supported, parse_color, Frame};
use crate::{DualFrames, RenderError, RenderStyle};
use flat_core::{finite_or, Layer, LayerKind, Project, Slide, TransitionKind};
use std::collections::HashMap;

fn valid(f: &Frame) -> bool {
    canvas_size_supported(f.width, f.height) && f.is_valid()
}

/// A raw-time cut under a straight-alpha still or sequence frame.
pub fn composite_stinger_transition(
    from: &Frame,
    to: &Frame,
    progress: f64,
    duration_ms: u64,
    cut_point_ms: u64,
    overlay: Option<&Frame>,
) -> Frame {
    if !valid(from) {
        return to.clone();
    }
    if !valid(to) {
        return from.clone();
    }
    if duration_ms == 0 || progress >= 1.0 {
        return to.clone();
    }
    if progress.is_nan() || progress < 0.0 {
        return from.clone();
    }
    let (w, h) = (from.width, from.height);
    let cut = cut_point_ms.min(duration_ms) as f64 / duration_ms as f64;
    let mut base = if progress < cut {
        from.clone()
    } else if (to.width, to.height) == (w, h) {
        to.clone()
    } else {
        to.cover_resize(w, h)
    };
    if let Some(image) = overlay.filter(|frame| valid(frame)) {
        if (image.width, image.height) == (w, h) {
            base.composite(image, 0, 0, 1.0);
        } else {
            base.composite(&image.cover_resize(w, h), 0, 0, 1.0);
        }
    }
    base
}

/// Composite rendered scenes on the outgoing canvas. Magic Move normally runs
/// before rendering, so only a dissolve is possible for flattened inputs.
pub fn composite_transition(
    from: &Frame,
    to: &Frame,
    progress: f32,
    kind: TransitionKind,
    fade_color: [u8; 3],
) -> Frame {
    use TransitionKind::*;
    if kind == Stinger {
        return composite_stinger_transition(from, to, progress.into(), 2, 1, None);
    }
    if !valid(from) || (kind == Cut && valid(to)) {
        return to.clone();
    }
    if !valid(to) || progress.is_nan() || progress <= 0.0 {
        return from.clone();
    }
    if progress >= 1.0 {
        return to.clone();
    }
    let (w, h) = (from.width, from.height);
    let resized;
    let to = if (w, h) == (to.width, to.height) {
        to
    } else {
        resized = to.cover_resize(w, h);
        &resized
    };
    let mut out = from.clone();
    if matches!(kind, Fade | FadeToColor | MagicMove) {
        let [r, g, b] = fade_color;
        let color = [r, g, b, 255];
        let (base, weight) = if kind != FadeToColor {
            (from, progress)
        } else if progress <= 0.5 {
            (from, progress * 2.0)
        } else {
            (to, (1.0 - progress) * 2.0)
        };
        for (i, channel) in out.data.iter_mut().enumerate() {
            let a = base.data[i] as f32;
            let b = if kind == FadeToColor {
                color[i % 4]
            } else {
                to.data[i]
            };
            *channel = (a + (b as f32 - a) * weight).round() as u8;
        }
        return out;
    }
    // Direction names identify the edge where the incoming scene appears.
    let (dx, dy) = match kind {
        SwipeLeft | SlideLeft => (w as i32, 0),
        SwipeRight | SlideRight => (-(w as i32), 0),
        SwipeUp | SlideUp => (0, h as i32),
        SwipeDown | SlideDown => (0, -(h as i32)),
        _ => {
            crate::transitions::apply(&mut out, from, to, kind, progress.into());
            return out;
        }
    };
    let x = (dx as f32 * progress).round() as i32;
    let y = (dy as f32 * progress).round() as i32;
    let mut copy = |src: &Frame, x: i32, y: i32| {
        let stride = w as usize * 4;
        let bytes = stride - x.unsigned_abs() as usize * 4;
        for row in y.max(0)..(h as i32 + y).min(h as i32) {
            let dest = row as usize * stride + x.max(0) as usize * 4;
            let start = (row - y) as usize * stride + (-x).max(0) as usize * 4;
            out.data[dest..dest + bytes].copy_from_slice(&src.data[start..start + bytes]);
        }
    };
    if matches!(kind, SlideLeft | SlideRight | SlideUp | SlideDown) {
        copy(from, x, y);
    }
    copy(to, x - dx, y - dy);
    out
}

pub trait Renderer {
    fn render_slide(&self, slide: &Slide, width: u32, height: u32) -> Result<Frame, RenderError>;
    fn render_project(&self, project: &Project, slide_index: usize) -> Result<Frame, RenderError>;
    fn render_dual(&self, project: &Project, slide_index: usize) -> Result<DualFrames, RenderError>;
}

#[derive(Debug, Clone)]
pub struct SoftwareRenderer {
    pub style: RenderStyle,
    segmentation: std::sync::Arc<crate::segment::Pipeline>,
}

/// A fallible software render with optional, non-panicking pixel access.
#[derive(Debug)]
pub struct CanvasResult(Result<Frame, RenderError>);

impl CanvasResult {
    pub fn pixel(&self, x: impl Into<i64>, y: impl Into<i64>) -> Option<[u8; 4]> {
        self.0.as_ref().ok()?.pixel(x, y)
    }
    pub fn into_result(self) -> Result<Frame, RenderError> { self.0 }
    pub fn unwrap(self) -> Frame { self.0.unwrap() }
    pub fn expect(self, message: &str) -> Frame { self.0.expect(message) }
}

impl Default for SoftwareRenderer {
    fn default() -> Self {
        Self::new()
    }
}

impl SoftwareRenderer {
    pub fn new() -> Self {
        Self::with_style(RenderStyle::default())
    }

    pub fn with_segmenter(mut self, backend: std::sync::Arc<dyn crate::segment::Segmenter>) -> Self {
        self.segmentation = std::sync::Arc::new(crate::segment::Pipeline::new(backend));
        self
    }

    pub fn segment_stats(&self) -> crate::segment::SegmentStats {
        self.segmentation.stats()
    }

    pub fn with_style(style: RenderStyle) -> Self {
        Self { style, segmentation: Default::default() }
    }

    /// Renders a slide at the target canvas size, substituting captured frames
    /// for the matching capture, guest, media and browser layers.
    pub fn render_canvas(
        &self,
        slide: &Slide,
        source_size: (u32, u32),
        target_size: (u32, u32),
        cover: bool,
        video_frames: &HashMap<String, Frame>,
    ) -> CanvasResult {
        CanvasResult(self.render_with_widgets(slide, source_size, target_size, cover, video_frames, WidgetSnapshot::new(None)))
    }

    pub fn render_with_widgets(
        &self,
        slide: &Slide,
        source_size: (u32, u32),
        target_size: (u32, u32),
        cover: bool,
        video_frames: &HashMap<String, Frame>,
        widgets: WidgetSnapshot<'_>,
    ) -> Result<Frame, RenderError> {
        let (width, height) = target_size;
        let mapping = Self::mapping(source_size.0, source_size.1, width, height, cover);
        self.render_internal(slide, width, height, mapping, Some(video_frames), widgets)
    }

    fn identity_mapping() -> Mapping {
        Mapping {
            scale: 1.0,
            offset_x: 0.0,
            offset_y: 0.0,
        }
    }

    pub(crate) fn mapping(source_w: u32, source_h: u32, target_w: u32, target_h: u32, cover: bool) -> Mapping {
        let sw = source_w.max(1) as f32;
        let sh = source_h.max(1) as f32;
        let tw = target_w.max(1) as f32;
        let th = target_h.max(1) as f32;
        let scale = if cover {
            (tw / sw).max(th / sh)
        } else {
            (tw / sw).min(th / sh)
        };
        Mapping {
            scale,
            offset_x: (tw - sw * scale) * 0.5,
            offset_y: (th - sh * scale) * 0.5,
        }
    }

    fn render_internal(
        &self,
        slide: &Slide,
        target_w: u32,
        target_h: u32,
        mapping: Mapping,
        video_frames: Option<&HashMap<String, Frame>>,
        widgets: WidgetSnapshot<'_>,
    ) -> Result<Frame, RenderError> {
        // 出力キャンバスは 8K(7680x4320、縦向きは 4320x7680)まで。超える要求は確保前に拒否する
        if !canvas_size_supported(target_w, target_h) {
            return Err(RenderError::InvalidDimensions {
                width: target_w,
                height: target_h,
            });
        }
        let background = parse_color(&slide.background);
        let mut frame = Frame::filled(target_w, target_h, background);

        for layer in draw_order(slide) {
            let captured = video_frames.and_then(|frames| capture(layer, frames));
            self.draw_layer(&mut frame, layer, mapping, captured, widgets);
        }
        Ok(frame)
    }

    fn draw_layer(
        &self,
        frame: &mut Frame,
        layer: &Layer,
        mapping: Mapping,
        captured: Option<&Frame>,
        widgets: WidgetSnapshot<'_>,
    ) {
        let Some(prepared) = self.prepare_layer((frame.width, frame.height), layer, mapping)
        else {
            return;
        };
        let mut temp = prepared.paint(layer, mapping, captured, widgets);
        let PreparedLayer {
            filters,
            sample,
            region,
            crop,
            radius,
            opacity,
            shadow,
            blur,
            work,
            content,
        } = prepared;
        if filters.iter().any(crate::segment::active) {
            let (w, h) = crate::segment::proxy_size(region.full_w, region.full_h);
            let proxy = if let Some(source) = captured {
                source.cover_resize(w, h)
            } else {
                let mut image = Frame::new(w, h);
                let scale = mapping.scale * w.max(h) as f32 / region.full_w.max(region.full_h) as f32;
                let tile = LayerRegion { full_w: w, full_h: h, x0: 0, y0: 0 };
                draw_layer_content(&mut image, layer, scale, tile, widgets);
                image
            };
            let mattes = self.segmentation.run(&layer.id, widgets.now_ms, proxy, filters);
            crate::filters::apply_with_mattes(&mut temp, filters, sample, &mattes);
        } else {
            crate::filters::apply_region(&mut temp, filters, sample);
        }
        if let Some(bounds) = crop {
            apply_crop_mask(&mut temp, bounds, region);
        }
        if radius > 0.0 {
            temp.apply_rounded_mask_region(
                radius,
                region.full_w,
                region.full_h,
                region.x0,
                region.y0,
            );
        }
        let (dest_x, dest_y) = if blur > 0 {
            let mut padded = Frame::new((work.2 - work.0) as u32, (work.3 - work.1) as u32);
            padded.composite(
                &temp,
                (content.0 - work.0) as i32,
                (content.1 - work.1) as i32,
                1.0,
            );
            padded.gaussian_blur(blur);
            temp = padded;
            (work.0 as i32, work.1 as i32)
        } else {
            (content.0 as i32, content.1 as i32)
        };

        if shadow {
            self.composite_shadow(frame, &temp, dest_x, dest_y, opacity);
        }
        frame.composite(&temp, dest_x, dest_y, opacity);
    }

    pub(crate) fn prepare_layer<'a>(
        &self,
        size: (u32, u32),
        layer: &'a Layer,
        mapping: Mapping,
    ) -> Option<PreparedLayer<'a>> {
        let Geometry {
            t,
            edges: [x0, y0, x1, y1],
            width_f,
            height_f,
            blur,
        } = geometry(layer, mapping)?;
        if ![x0, y0, x1, y1].iter().all(|x| x.is_finite()) {
            return None;
        }
        // Leave enough transparent space for the Gaussian kernel on all sides.
        let pad = blur as i64 * 2;
        let canvas_w = size.0 as i64;
        let canvas_h = size.1 as i64;
        let shadow = self.style.drop_shadow && layer_has_shadow(&layer.kind);
        // margin はガウスカーネル到達範囲(<= pad)と影の到達範囲の和
        let margin = pad + if shadow { self.shadow_pad() } else { 0 };
        // 可視領域(margin 込み)の外側 LAYER_GUARD より遠い部分を f64 のまま切り落としてから整数化する。
        // 可視領域の近傍(余白込み)はクリップされないので結果は変わらず、内容の配置(中央寄せ・crop 等)も
        // 通常の大きさのレイヤーでは元の矩形基準のまま保たれる
        let cx0 = x0.max(-(margin as f64) - LAYER_GUARD);
        let cy0 = y0.max(-(margin as f64) - LAYER_GUARD);
        let cx1 = x1.min((canvas_w + margin) as f64 + LAYER_GUARD);
        let cy1 = y1.min((canvas_h + margin) as f64 + LAYER_GUARD);
        if cx1 <= cx0 || cy1 <= cy0 {
            return None;
        }
        let origin_x = cx0.round() as i64;
        let origin_y = cy0.round() as i64;
        let full_w = if cx0 == x0 && cx1 == x1 {
            width_f
        } else {
            cx1 - cx0
        };
        let full_h = if cy0 == y0 && cy1 == y1 {
            height_f
        } else {
            cy1 - cy0
        };
        let full_w = full_w.round().max(1.0) as i64;
        let full_h = full_h.round().max(1.0) as i64;
        // ぼかし余白込みのレイヤー矩形
        let padded = (
            origin_x - pad,
            origin_y - pad,
            origin_x + full_w + pad,
            origin_y + full_h + pad,
        );
        if padded.0 >= canvas_w || padded.1 >= canvas_h || padded.2 <= 0 || padded.3 <= 0 {
            return None;
        }

        // 作業領域 = 余白込みレイヤー矩形 ∩ (キャンバスを margin だけ広げた範囲)。
        // 作業領域の内側の切れ目はキャンバス内の画素に影響せず、クリップ無しの描画と一致する
        let work = (
            padded.0.max(-margin),
            padded.1.max(-margin),
            padded.2.min(canvas_w + margin),
            padded.3.min(canvas_h + margin),
        );
        // 作業領域のうちレイヤー本体(余白を除く)にかかる部分
        let content = (
            work.0.max(origin_x),
            work.1.max(origin_y),
            work.2.min(origin_x + full_w),
            work.3.min(origin_y + full_h),
        );
        if content.0 >= content.2 || content.1 >= content.3 {
            return None;
        }
        let region = LayerRegion {
            full_w: full_w as u32,
            full_h: full_h as u32,
            x0: (content.0 - origin_x) as u32,
            y0: (content.1 - origin_y) as u32,
        };
        let content_w = (content.2 - content.0) as u32;
        let content_h = (content.3 - content.1) as u32;

        // Never key out a privacy mask, even if a project supplies filters for it.
        let filters: &[_] = if layer.is_privacy_mask() {
            &[]
        } else {
            &layer.filters
        };
        let sample = region.source_window(filters, content_w, content_h);
        // crop はクリップ前の元の矩形 (x0, y0)-(x1, y1) に f64 で適用してから、レイヤー局所座標
        // (origin 基準)へ移して可視範囲にクランプする。クリップ後の幅に掛けると、巨大レイヤーで
        // crop の位置が元の矩形とずれる
        let mut crop = t.crop;
        crop.sanitize();
        let crop = if crop.left > 0.0 || crop.top > 0.0 || crop.right > 0.0 || crop.bottom > 0.0 {
            let local = |edge: f64, origin: i64, full: i64| {
                (edge - origin as f64)
                    .round()
                    .clamp(-1.0, full as f64 + 1.0) as i64
            };
            let bounds = (
                local(x0 + width_f * crop.left as f64, origin_x, full_w),
                local(y0 + height_f * crop.top as f64, origin_y, full_h),
                local(x1 - width_f * crop.right as f64, origin_x, full_w),
                local(y1 - height_f * crop.bottom as f64, origin_y, full_h),
            );
            Some(bounds)
        } else {
            None
        };
        let radius = t.corner_radius * mapping.scale;
        Some(PreparedLayer {
            filters,
            sample,
            region,
            crop,
            radius,
            opacity: t.opacity,
            shadow,
            blur,
            work,
            content,
        })
    }

    /// 影フレームの余白(ぼかしとオフセットの到達範囲を含む)
    pub(crate) fn shadow_pad(&self) -> i64 {
        // A pad over 4095 can never fit the software shadow texture limit.
        let offset = |v: f32| (v.abs().ceil() as i64).min(4096);
        (i64::from(self.style.shadow_blur) * 2
            + offset(self.style.shadow_offset_x)
            + offset(self.style.shadow_offset_y)
            + 2)
        .min(4096)
    }

    fn composite_shadow(
        &self,
        frame: &mut Frame,
        source: &Frame,
        dest_x: i32,
        dest_y: i32,
        opacity: f32,
    ) {
        let blur = self.style.shadow_blur;
        let pad = self.shadow_pad().clamp(0, i32::MAX as i64) as i32;
        let pad_u = pad.max(0) as u32;
        let sw = source.width + pad_u * 2;
        let sh = source.height + pad_u * 2;
        if sw > 8192 || sh > 8192 {
            return;
        }
        let mut shadow = Frame::new(sw, sh);
        let shadow_alpha = (self.style.shadow_color[3] as f32 / 255.0) * opacity * 0.65;
        for y in 0..source.height {
            for x in 0..source.width {
                let idx = ((y * source.width + x) * 4) as usize;
                let a = source.data[idx + 3] as f32 / 255.0;
                if a <= 0.0 {
                    continue;
                }
                let color = [
                    self.style.shadow_color[0],
                    self.style.shadow_color[1],
                    self.style.shadow_color[2],
                    (a * shadow_alpha * 255.0).clamp(0.0, 255.0).round() as u8,
                ];
                shadow.set_pixel(x as i32 + pad, y as i32 + pad, color);
            }
        }
        if blur > 0 {
            shadow.box_blur(blur);
        }
        let offset_x = self.style.shadow_offset_x.round() as i32;
        let offset_y = self.style.shadow_offset_y.round() as i32;
        frame.composite(
            &shadow,
            dest_x - pad + offset_x,
            dest_y - pad + offset_y,
            1.0,
        );
    }
}

pub(crate) fn draw_order(slide: &Slide) -> Vec<&Layer> {
    let mut layers: Vec<&Layer> = slide
        .layers
        .iter()
        .filter(|l| l.transform.visible)
        .collect();
    flat_core::sort_layers_for_draw(&mut layers);
    layers
}

pub(crate) fn capture<'a>(layer: &Layer, frames: &'a HashMap<String, Frame>) -> Option<&'a Frame> {
    match &layer.kind {
        LayerKind::Screen { source_id } | LayerKind::Window { source_id, .. } => {
            frames.get(source_id)
        }
        LayerKind::Camera { device_id } => frames.get(device_id),
        LayerKind::Guest { room_id, .. } => frames.get(&layer.id).or_else(|| frames.get(room_id)),
        LayerKind::Image { path } | LayerKind::Media { path, .. } => {
            frames.get(&layer.id).or_else(|| frames.get(path))
        }
        LayerKind::Browser { .. } => frames.get(&layer.id),
        _ => None,
    }
}

pub(crate) struct Geometry {
    pub t: flat_core::Transform,
    pub edges: [f64; 4],
    pub width_f: f64,
    pub height_f: f64,
    pub blur: u32,
}

pub(crate) struct PreparedLayer<'a> {
    pub filters: &'a [flat_core::LayerFilter],
    pub region: LayerRegion,
    pub sample: LayerRegion,
    pub crop: Option<(i64, i64, i64, i64)>,
    pub radius: f32,
    pub opacity: f32,
    pub shadow: bool,
    pub blur: u32,
    pub work: (i64, i64, i64, i64),
    pub content: (i64, i64, i64, i64),
}

impl PreparedLayer<'_> {
    pub fn content_size(&self) -> (u32, u32) {
        let (x, y, right, bottom) = self.content;
        ((right - x) as u32, (bottom - y) as u32)
    }

    pub fn paint(
        &self,
        layer: &Layer,
        mapping: Mapping,
        captured: Option<&Frame>,
        widgets: WidgetSnapshot<'_>,
    ) -> Frame {
        let sample = self.sample;
        let (content_w, content_h) = self.content_size();
        let paint = |tile: LayerRegion, w, h| {
            if let Some(captured) = captured {
                captured.cover_resize_region(tile.full_w, tile.full_h, tile.x0, tile.y0, w, h)
            } else {
                let mut temp = Frame::new(w, h);
                draw_layer_content(&mut temp, layer, mapping.scale, tile, widgets);
                temp
            }
        };
        // A wrapped source window spans at most four rectangles.
        let left = content_w.min(sample.full_w - sample.x0);
        let top = content_h.min(sample.full_h - sample.y0);
        if left == content_w && top == content_h {
            paint(sample, content_w, content_h)
        } else {
            let mut image = Frame::new(content_w, content_h);
            for (x0, dx, w) in [(sample.x0, 0, left), (0, left, content_w - left)] {
                for (y0, dy, h) in [(sample.y0, 0, top), (0, top, content_h - top)] {
                    if w == 0 || h == 0 {
                        continue;
                    }
                    let tile = paint(LayerRegion { x0, y0, ..sample }, w, h);
                    for (row, pixels) in tile.data.chunks_exact(w as usize * 4).enumerate() {
                        let start = ((dy as usize + row) * content_w as usize + dx as usize) * 4;
                        image.data[start..start + pixels.len()].copy_from_slice(pixels);
                    }
                }
            }
            image
        }
    }
}

pub(crate) fn geometry(layer: &Layer, mapping: Mapping) -> Option<Geometry> {
    let mut t = layer.transform;
    // 幅・高さは MAGIC_UNION_EXTENT_LIMIT まで保つ(目隠し union の右端・下端を切り詰めない)
    t.sanitize_for_draw();
    if !t.visible || t.opacity <= 0.0 || t.width <= 0.0 || t.height <= 0.0 {
        return None;
    }
    // 端点 (x0, x1) / (y0, y1) を f64 のまま出力座標系へ写像する。
    // 先に幅を上限クランプすると、左端が遠くにある巨大レイヤー(目隠し)の右端がずれて可視領域から外れる
    let scale = mapping.scale as f64;
    let width_f = t.width as f64 * scale;
    let height_f = t.height as f64 * scale;
    let x0 = mapping.offset_x as f64 + t.x as f64 * scale;
    let y0 = mapping.offset_y as f64 + t.y as f64 * scale;
    let x1 = x0 + width_f;
    let y1 = y0 + height_f;
    // ぼかし半径の上限は元(クリップ前)のレイヤーサイズ基準(クリップで結果が変わらないように)
    let blur = if t.blur_radius > 0.0 {
        let radius = (t.blur_radius * mapping.scale * 0.5)
            .round()
            .clamp(1.0, 256.0) as u32;
        let min_side = width_f.round().min(height_f.round()).max(1.0);
        radius.min((min_side / 2.0).floor().clamp(1.0, 256.0) as u32)
    } else {
        0
    };
    Some(Geometry {
        t,
        edges: [x0, y0, x1, y1],
        width_f,
        height_f,
        blur,
    })
}

impl Renderer for SoftwareRenderer {
    fn render_slide(&self, slide: &Slide, width: u32, height: u32) -> Result<Frame, RenderError> {
        self.render_internal(slide, width, height, Self::identity_mapping(), None, WidgetSnapshot::new(None))
    }

    fn render_project(&self, project: &Project, slide_index: usize) -> Result<Frame, RenderError> {
        let slide = project
            .slides
            .get(slide_index)
            .ok_or(RenderError::SlideOutOfRange {
                index: slide_index,
                len: project.slides.len(),
            })?;
        let width = if project.canvas_width == 0 {
            1
        } else {
            project.canvas_width
        };
        let height = if project.canvas_height == 0 {
            1
        } else {
            project.canvas_height
        };
        let mut frame = self.render_internal(slide, width, height, Self::identity_mapping(), None, WidgetSnapshot::new(project.comments.last()).with_subtitle_style(project.subtitle_style))?;
        apply_smart_zoom(&mut frame, &project.smart_zoom);
        Ok(frame)
    }

    fn render_dual(&self, project: &Project, slide_index: usize) -> Result<DualFrames, RenderError> {
        let slide = project
            .slides
            .get(slide_index)
            .ok_or(RenderError::SlideOutOfRange {
                index: slide_index,
                len: project.slides.len(),
            })?;
        let source_w = project.canvas_width.max(1);
        let source_h = project.canvas_height.max(1);
        let landscape_spec = &project.dual_canvas.landscape;
        let portrait_spec = &project.dual_canvas.portrait;
        for spec in [landscape_spec, portrait_spec] {
            if !canvas_size_supported(spec.width, spec.height) {
                return Err(RenderError::InvalidDimensions {
                    width: spec.width,
                    height: spec.height,
                });
            }
        }
        let auto_reframe = project.dual_canvas.auto_reframe;
        let landscape_map = Self::mapping(
            source_w,
            source_h,
            landscape_spec.width,
            landscape_spec.height,
            auto_reframe,
        );
        let portrait_map = Self::mapping(
            source_w,
            source_h,
            portrait_spec.width,
            portrait_spec.height,
            auto_reframe,
        );
        let widgets = WidgetSnapshot::new(project.comments.last()).with_subtitle_style(project.subtitle_style);
        let mut landscape = self.render_internal(
            slide,
            landscape_spec.width,
            landscape_spec.height,
            landscape_map,
            None,
            widgets,
        )?;
        let mut portrait = self.render_internal(
            slide,
            portrait_spec.width,
            portrait_spec.height,
            portrait_map,
            None,
            widgets,
        )?;
        apply_smart_zoom(&mut landscape, &project.smart_zoom);
        apply_smart_zoom(&mut portrait, &project.smart_zoom);
        Ok(DualFrames {
            landscape,
            portrait,
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Mapping {
    pub scale: f32,
    pub offset_x: f32,
    pub offset_y: f32,
}

/// 可視領域(余白込み)からこれ以上離れたレイヤーの部分は描画前に切り落とす。
/// クリップ後のレイヤー全体の大きさ・オフセットが u32 に収まるようにするための上限(実際のバッファはさらに可視領域近傍だけ)
const LAYER_GUARD: f64 = (1u64 << 29) as f64;

/// レイヤー全体 `full_w x full_h` のうち、描画バッファ(フレーム)が受け持つ部分矩形。
/// バッファの画素 (0, 0) はレイヤー座標 (x0, y0) に対応する。
#[derive(Debug, Clone, Copy)]
pub(crate) struct LayerRegion {
    pub full_w: u32,
    pub full_h: u32,
    pub x0: u32,
    pub y0: u32,
}

impl LayerRegion {
    /// レイヤー座標の矩形をバッファに塗る(バッファ外は切り捨て)
    #[allow(clippy::too_many_arguments)]
    fn fill_rect(
        self,
        frame: &mut Frame,
        x: i64,
        y: i64,
        width: i64,
        height: i64,
        color: [u8; 4],
        opacity: f32,
    ) {
        if width <= 0 || height <= 0 {
            return;
        }
        let x0 = (x - self.x0 as i64).max(0);
        let y0 = (y - self.y0 as i64).max(0);
        let x1 = (x + width - self.x0 as i64).min(frame.width as i64);
        let y1 = (y + height - self.y0 as i64).min(frame.height as i64);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        frame.fill_rect(
            x0 as i32,
            y0 as i32,
            (x1 - x0) as i32,
            (y1 - y0) as i32,
            color,
            opacity,
        );
    }

    /// レイヤー座標 → バッファ座標(遠すぎる値は画面外のまま i32 に収める)
    fn local_x(self, x: i64) -> i32 {
        (x - self.x0 as i64).clamp(-(1 << 28), 1 << 28) as i32
    }

    fn local_y(self, y: i64) -> i32 {
        (y - self.y0 as i64).clamp(-(1 << 28), 1 << 28) as i32
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text(
        self,
        frame: &mut Frame,
        text: &str,
        x: i64,
        y: i64,
        scale: u32,
        color: [u8; 4],
        opacity: f32,
    ) {
        frame.draw_text(text, self.local_x(x), self.local_y(y), scale, color, opacity);
    }
}

/// `bounds` (レイヤー局所座標の [x0, x1) x [y0, y1))の外側を透明にする
fn apply_crop_mask(frame: &mut Frame, bounds: (i64, i64, i64, i64), region: LayerRegion) {
    let (x0, y0, x1, y1) = bounds;
    for py in 0..frame.height {
        let gy = region.y0 as i64 + py as i64;
        for px in 0..frame.width {
            let gx = region.x0 as i64 + px as i64;
            if gx < x0 || gx >= x1 || gy < y0 || gy >= y1 {
                let idx = ((py * frame.width + px) * 4) as usize;
                frame.data[idx..idx + 4].copy_from_slice(&[0, 0, 0, 0]);
            }
        }
    }
}

fn layer_has_shadow(kind: &LayerKind) -> bool {
    matches!(
        kind,
        LayerKind::CommentPin { .. }
            | LayerKind::Text { .. }
            | LayerKind::SubtitleOverlay { .. }
            | LayerKind::Camera { .. }
    )
}

/// `step` 間隔の格子位置のうち、バッファの範囲 [start, end) にかかり得る最初の位置
fn first_step_at_or_before(start: i64, origin: i64, step: i64) -> i64 {
    if start <= origin {
        return origin;
    }
    origin + (start - origin).div_euclid(step) * step
}

/// レイヤー全体の内容のうち `region` の部分だけを `frame` に描く
fn draw_layer_content(frame: &mut Frame, layer: &Layer, scale_factor: f32, region: LayerRegion, widgets: WidgetSnapshot<'_>) {
    let w = region.full_w as i64;
    let h = region.full_h as i64;
    let wf = region.full_w as f32;
    let hf = region.full_h as f32;
    // バッファが受け持つレイヤー座標の範囲
    let view_x1 = region.x0 as i64 + frame.width as i64;
    let view_y0 = region.y0 as i64;
    let view_y1 = view_y0 + frame.height as i64;
    match &layer.kind {
        LayerKind::ColorCard { color } => {
            let c = parse_color(color);
            region.fill_rect(frame, 0, 0, w, h, c, 1.0);
        }
        LayerKind::Screen { source_id } => {
            draw_placeholder(frame, [24, 34, 54, 255], [36, 52, 84, 255], true, region);
            if hf >= 24.0 {
                let label = if source_id.is_empty() {
                    "SCREEN".to_string()
                } else {
                    format!("SCREEN {source_id}")
                };
                let s = (scale_factor * 2.0).round().clamp(1.0, 4.0) as u32;
                let ty = (hf - 10.0 * s as f32).max(4.0) as i64;
                region.draw_text(frame, &label, 8, ty, s, [210, 225, 255, 255], 0.9);
            }
        }
        LayerKind::Window { title, .. } => {
            // バッファは全面がレイヤー本体なので、全体の塗りつぶしは fill と同じ
            frame.fill([30, 32, 40, 255]);
            let bar = (hf * 0.16).clamp(6.0, 48.0) as i64;
            region.fill_rect(frame, 0, 0, w, bar, [58, 62, 74, 255], 1.0);
            for i in 0..3 {
                region.fill_rect(frame, 8 + i * 14, (bar / 2 - 3).max(2), 6, 6, [220, 90, 80, 255], 1.0);
            }
            let title_text = if title.is_empty() { "WINDOW" } else { title.as_str() };
            let s = ((hf / 24.0).round() as u32).clamp(1, 3);
            region.draw_text(
                frame,
                title_text,
                56,
                (bar / 2 - 4 * s as i64).max(2),
                s,
                [230, 232, 240, 255],
                1.0,
            );
            let first = bar + 8;
            let mut y = first_step_at_or_before(view_y0 - 2, first, 14);
            while y < h && y < view_y1 {
                region.fill_rect(frame, 8, y, (w - 16).max(0), 2, [48, 52, 64, 255], 0.7);
                y += 14;
            }
        }
        LayerKind::Camera { .. } => {
            frame.fill([18, 20, 26, 255]);
        }
        LayerKind::Guest { .. } | LayerKind::Media { .. } | LayerKind::Browser { .. } => {
            let (title, detail, accent) = match &layer.kind {
                LayerKind::Guest { guest_name, room_id, .. } => (
                    if guest_name.is_empty() { "Guest" } else { guest_name.as_str() },
                    format!("GUEST / {room_id}"),
                    [103, 222, 190, 255],
                ),
                LayerKind::Media { path, playing, looping, .. } => {
                    let file = path.rsplit(['/', '\\']).next().filter(|s| !s.is_empty()).unwrap_or("MEDIA");
                    let state = if *playing { "PLAY" } else { "PAUSED" };
                    let repeat = if *looping { " / LOOP" } else { "" };
                    (file, format!("{state}{repeat}"), [103, 222, 190, 255])
                }
                LayerKind::Browser { width, height, fps, .. } => {
                    ("BROWSER", format!("{width}x{height} / {fps} FPS"), [145, 189, 255, 255])
                }
                _ => unreachable!(),
            };
            frame.fill([23, 29, 41, 255]);
            let bar = (h / 4).clamp(12, 72);
            region.fill_rect(frame, 0, 0, w, bar, [42, 52, 71, 255], 1.0);
            region.fill_rect(frame, 0, 0, 4, bar, accent, 1.0);
            let size = (bar / 14).clamp(1, 4) as u32;
            let title: String = title.chars().take(128).collect();
            let scale = fit_text_scale(&title, region.full_w.saturating_sub(20), size);
            region.draw_text(frame, &title, 10, bar / 2 - 4 * i64::from(scale), scale, [235, 240, 250, 255], 1.0);
            let scale = fit_text_scale(&detail, region.full_w.saturating_sub(20), size);
            region.draw_text(frame, &detail, 10, (h + bar) / 2 - 4 * i64::from(scale), scale, accent, 1.0);
        }
        LayerKind::Image { path } => {
            frame.fill([50, 44, 62, 255]);
            let cell = 12.max(8 * scale_factor as u32) as i64;
            let step = cell * 2;
            let view_x0 = region.x0 as i64;
            let mut y = first_step_at_or_before(view_y0, 0, step);
            while y < h && y < view_y1 {
                let mut x = first_step_at_or_before(view_x0, 0, step);
                while x < w && x < view_x1 {
                    region.fill_rect(frame, x, y, cell, cell, [70, 62, 86, 255], 1.0);
                    x += step;
                }
                y += step;
            }
            let s = (scale_factor * 1.5).round().clamp(1.0, 3.0) as u32;
            let label = if path.is_empty() { "IMAGE" } else { path.as_str() };
            region.draw_text(frame, label, 6, 6, s, [240, 236, 250, 255], 0.9);
        }
        LayerKind::Text { text, font_size, font_family, color } => {
            let size = finite_or(*font_size, 32.0).clamp(1.0, 1024.0) * scale_factor;
            crate::font::paint(frame, region, text, font_family.as_deref(), size, parse_color(color));
        }
        LayerKind::CommentPin {
            author, message, ..
        } => {
            let bg = [24, 24, 30, 240];
            region.fill_rect(frame, 0, 0, w, h, bg, 1.0);
            let accent_w = (wf * 0.02).clamp(3.0, 10.0) as i64;
            region.fill_rect(frame, 0, 0, accent_w, h, [47, 111, 237, 255], 1.0);
            let pad = ((hf * 0.12) as i64).max(4);
            let author_scale = (hf / 42.0).round().clamp(1.0, 4.0) as u32;
            let msg_scale = (hf / 24.0).round().clamp(1.0, 5.0) as u32;
            let tx = accent_w + pad;
            region.draw_text(frame, author, tx, pad, author_scale, [130, 180, 255, 255], 1.0);
            let my = pad + (author_scale as i64) * 10 + 2;
            region.draw_text(frame, message, tx, my, msg_scale, [245, 245, 250, 255], 1.0);
        }
        LayerKind::Widget {
            widget_kind, label, duration_sec, running, started_at_ms, elapsed_ms,
            accent_color, bg_color, text_color,
        } => {
            if *widget_kind == WidgetKind::ChatAlert && widgets.comment.is_none() {
                return;
            }
            let unit = h.min(w / 2).max(1);
            let pad = (unit / 7).max(1);
            frame.fill_rounded_rect(region.local_x(0) as f32, region.local_y(0) as f32,
                wf, hf, unit as f32 * 0.1, *bg_color, 1.0);
            region.fill_rect(frame, 0, pad, (unit / 24).max(1), h - pad * 2, *accent_color, 1.0);
            let available = (w - 2 * pad).max(1);
            let mut line = |text: &str, center: i64, size: i64, color| {
                let scale = (size / 16).clamp(1, 32);
                let mut remaining = available;
                let chars = text.chars().take(256).take_while(|&ch| {
                    remaining -= i64::from(subtitle_glyph(ch)[0]) * scale;
                    remaining >= 0
                });
                draw_glyphs(frame, region, chars, (pad, center - 8 * scale), scale, color);
            };
            if *widget_kind == WidgetKind::ChatAlert {
                if let Some(comment) = widgets.comment {
                    line(label, h / 5, unit / 5, *accent_color);
                    line(&comment.author, h * 9 / 20, unit / 5, *text_color);
                    line(&comment.message, h * 3 / 4, unit / 4, *text_color);
                }
            } else {
                line(label, h / 4, unit / 5, *accent_color);
                let clock = format_widget_clock(*widget_kind, *duration_sec, *running,
                    *started_at_ms, *elapsed_ms, widgets.now_ms);
                let scale = (unit / 16).min(available / (clock.len() as i64 * 6 - 1)).clamp(1, 32);
                region.draw_text(frame, &clock, pad, h * 2 / 3 - 7 * scale / 2, scale as u32, *text_color, 1.0);
            }
        }
        LayerKind::SubtitleOverlay { text, .. } => {
            draw_subtitle(frame, region, text, widgets.subtitle_style);
        }
    }
}

// See fonts/generate.py for the packed ranges. Only trusted, embedded data is read.
fn subtitle_glyph(ch: char) -> &'static [u8] {
    const DATA: &[u8] = include_bytes!("../fonts/subtitle.bin");
    const SIZE: usize = 33;
    let mut bytes = DATA;
    while !bytes.is_empty() {
        let start = u32::from_le_bytes(bytes[..4].try_into().unwrap());
        let end = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
        bytes = &bytes[8..];
        if (start..end).contains(&(ch as u32)) {
            let pos = (ch as u32 - start) as usize * SIZE;
            return &bytes[pos..pos + SIZE];
        }
        bytes = &bytes[(end - start) as usize * SIZE..];
    }
    // The first range starts at U+0020.
    let fallback = 8 + (b'?' - b' ') as usize * SIZE;
    &DATA[fallback..fallback + SIZE]
}

fn draw_subtitle(frame: &mut Frame, region: LayerRegion, text: &str, style: flat_core::SubtitleStyle) {
    use flat_core::SubtitleStyle;
    let lines = text.lines().take(2);
    let count = lines.clone().count().max(1) as i64;
    let width = i64::from(region.full_w);
    let height = i64::from(region.full_h);
    let advance = |ch| i64::from(subtitle_glyph(ch)[0]);
    let line_width = |line: &str| line.chars().map(advance).sum::<i64>();
    let max_width = (width - 8).max(0);
    let longest = lines.clone().map(line_width).max().unwrap_or(0).max(1);
    let band_top = match style {
        SubtitleStyle::Cinema => {
            let top = height / 4;
            region.fill_rect(frame, 0, top, width, height - top, [8, 10, 14, 196], 1.0);
            top
        }
        SubtitleStyle::Classic => {
            region.fill_rect(frame, 0, 0, width, height, [12, 12, 16, 190], 1.0);
            0
        }
        _ => 0,
    };
    let height = height - band_top;
    let scale = (max_width / longest).min(height / (count * 19)).clamp(1, 3);
    let ellipsis = "...";
    let ellipsis_width = line_width(ellipsis) * scale;
    let step = 19 * scale;
    let top = (height - (count * step - 3 * scale)) / 2;
    for (index, line) in lines.enumerate() {
        let color = if index == 0 { [255; 4] } else { [186, 230, 253, 255] };
        let mut rendered_width = line_width(line) * scale;
        let (prefix, suffix) = if rendered_width > max_width {
            if ellipsis_width > max_width {
                continue;
            }
            rendered_width = ellipsis_width;
            let end = line
                .char_indices()
                .find_map(|(offset, ch)| {
                    let next_width = rendered_width + advance(ch) * scale;
                    if next_width > max_width {
                        return Some(offset);
                    }
                    rendered_width = next_width;
                    None
                })
                .unwrap_or(line.len());
            (&line[..end], ellipsis)
        } else {
            (line, "")
        };
        let x = ((width - rendered_width) / 2).max(4);
        let y = if style == SubtitleStyle::Cinema { band_top + top.max(0) } else { top } + index as i64 * step;
        let chars = prefix.chars().chain(suffix.chars());
        if style == SubtitleStyle::Youtube && rendered_width > 0 {
            region.fill_rect(frame, x - 4, y - scale, rendered_width + 8, 18 * scale, [8, 8, 12, 216], 1.0);
        }
        if style == SubtitleStyle::Outline {
            for dx in [-scale, 0, scale] {
                for dy in [-scale, 0, scale] {
                    if dx != 0 || dy != 0 {
                        draw_glyphs(frame, region, chars.clone(), (x + dx, y + dy), scale, [8, 10, 14, 245]);
                    }
                }
            }
        }
        draw_glyphs(frame, region, chars, (x, y), scale, color);
    }
}

fn draw_glyphs(
    frame: &mut Frame, region: LayerRegion, chars: impl Iterator<Item = char>,
    (mut x, y): (i64, i64), scale: i64, color: [u8; 4],
) {
    for ch in chars {
        if x >= i64::from(region.x0) + i64::from(frame.width) {
            break;
        }
        let glyph = subtitle_glyph(ch);
        if x + 16 * scale > i64::from(region.x0) {
            for (row, pair) in glyph[1..].chunks_exact(2).enumerate() {
                let mut bits = u16::from_le_bytes([pair[0], pair[1]]);
                while bits != 0 {
                    let col = i64::from(bits.trailing_zeros());
                    region.fill_rect(frame, x + col * scale, y + row as i64 * scale, scale, scale, color, 1.0);
                    bits &= bits - 1;
                }
            }
        }
        x += i64::from(glyph[0]) * scale;
    }
}

/// グラデーション(+格子)の下地。レイヤー全体を基準に、`region` の部分だけを描く
fn draw_placeholder(
    frame: &mut Frame,
    top: [u8; 4],
    bottom: [u8; 4],
    grid: bool,
    region: LayerRegion,
) {
    let w = frame.width;
    let h = frame.height;
    if w == 0 || h == 0 {
        return;
    }
    let full_w = region.full_w as i64;
    let full_h = region.full_h as i64;
    for y in 0..h {
        let t = (region.y0 as u64 + y as u64) as f32 / region.full_h.max(1) as f32;
        let color = [
            (top[0] as f32 + (bottom[0] as f32 - top[0] as f32) * t).round() as u8,
            (top[1] as f32 + (bottom[1] as f32 - top[1] as f32) * t).round() as u8,
            (top[2] as f32 + (bottom[2] as f32 - top[2] as f32) * t).round() as u8,
            255,
        ];
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            frame.data[idx..idx + 4].copy_from_slice(&color);
        }
    }
    if grid {
        let step = (full_w / 12).max(8);
        let line = [70, 95, 140, 120];
        let view_x1 = region.x0 as i64 + w as i64;
        let view_y1 = region.y0 as i64 + h as i64;
        let mut x = first_step_at_or_before(region.x0 as i64, 0, step);
        while x < full_w && x < view_x1 {
            region.fill_rect(frame, x, 0, 1, full_h, line, 0.5);
            x += step;
        }
        let mut y = first_step_at_or_before(region.y0 as i64, 0, step);
        while y < full_h && y < view_y1 {
            region.fill_rect(frame, 0, y, full_w, 1, line, 0.5);
            y += step;
        }
    }
}

pub fn fit_text_scale(text: &str, max_width: u32, initial: u32) -> u32 {
    let mut scale = initial.max(1);
    while scale > 1 && text_width(text, scale) > max_width {
        scale -= 1;
    }
    scale
}

#[test]
fn bilingual_subtitles_center_two_colored_lines() {
    assert_ne!(subtitle_glyph('日'), subtitle_glyph('本'));
    assert_ne!(subtitle_glyph('🌏'), subtitle_glyph('?'));
    let layer = Layer::new("sub", "sub", LayerKind::SubtitleOverlay {
        text: "こんにちは🌏\nHello\nignored".into(),
        language: None,
    });
    for (full_w, full_h) in [(160, 64), (1, 1)] {
        let mut frame = Frame::new(full_w, full_h);
        draw_layer_content(&mut frame, &layer, 1.0, LayerRegion { full_w, full_h, x0: 0, y0: 0 }, WidgetSnapshot::new(None));
        if full_h == 64 {
            let (top, bottom) = frame.data.split_at(frame.data.len() / 2);
            assert!(top.chunks_exact(4).any(|pixel| pixel == [255; 4]));
            assert!(bottom.chunks_exact(4).any(|pixel| pixel == [186, 230, 253, 255]));
        }
    }
}

#[test]
fn overflowing_subtitle_keeps_its_start_and_draws_an_ellipsis() {
    let mut frame = Frame::new(160, 64);
    let region = LayerRegion { full_w: 160, full_h: 64, x0: 0, y0: 0 };
    let text = "日".repeat(20) + "\nHello";
    draw_subtitle(&mut frame, region, &text, flat_core::SubtitleStyle::Classic);
    assert!((0..32).any(|y| (4..20).any(|x| frame.pixel(x, y) == Some([255; 4]))));

    let mut expected = Frame::new(160, 64);
    draw_subtitle(&mut expected, region, &("日".repeat(8) + "...\nHello"), flat_core::SubtitleStyle::Classic);
    assert_eq!(frame.data, expected.data);
}

#[test]
fn external_frames_override_media_and_browser_cards() {
    let render = |kind, frames: &HashMap<String, Frame>| {
        let layer = Layer::new("layer", "source", kind)
            .with_transform(flat_core::Transform::new(0.0, 0.0, 320.0, 180.0));
        SoftwareRenderer::new()
            .render_canvas(
                &Slide::new("slide", "slide").with_layers(vec![layer]),
                (320, 180),
                (320, 180),
                false,
                frames,
            )
            .unwrap()
    };
    let media = |playing| LayerKind::Media {
        path: "file.mp4".into(),
        playing,
        looping: true,
        volume: 1.0,
        muted: false,
    };
    let browser = LayerKind::Browser {
        url: "https://example.org".into(),
        width: 1280,
        height: 720,
        fps: 30,
        shutdown_when_hidden: false,
        refresh_on_activate: false,
        audio_routing: Default::default(),
        local_html: false,
        css: String::new(),
    };
    let mut frames = HashMap::new();
    assert_ne!(render(media(true), &frames), render(media(false), &frames));
    assert_ne!(render(browser.clone(), &frames), render(media(true), &frames));
    let mut input = Frame::new(4, 4);
    let color = [20, 200, 130, 255];
    input.fill(color);
    frames.insert("file.mp4".into(), input.clone());
    assert_eq!(render(media(true), &frames).pixel(100, 60), Some(color));
    frames.clear();
    frames.insert("layer".into(), input);
    assert_eq!(render(media(true), &frames).pixel(100, 60), Some(color));
    assert_eq!(render(browser, &frames).pixel(100, 60), Some(color));
}

/// Two sliding sums keep the work per pixel independent of the blur radius.
/// Clip the kernel at the edges so a corner pixel is never repeated.
pub fn apply_privacy_blur(frame: &mut Frame, strength: u32) {
    apply_scaled_privacy_blur(frame, strength, 1.0);
}

pub fn apply_scaled_privacy_blur(frame: &mut Frame, strength: u32, effect_scale: f32) {
    if !frame.is_valid() {
        return;
    }
    let radius = ((strength.clamp(4, 48) as f32 * effect_scale).round() as u32)
        .clamp(1, frame.width.max(frame.height)) as usize;
    let (w, h) = (frame.width as usize, frame.height as usize);
    let mut horizontal = vec![[0u8; 4]; w * h];
    for (row, out) in frame.data.chunks_exact(w * 4).zip(horizontal.chunks_exact_mut(w)) {
        let mut sum = [0u32; 4];
        for i in 0..w + radius {
            for c in 0..4 {
                if i < w {
                    sum[c] += u32::from(row[i * 4 + c]);
                }
                if i > 2 * radius {
                    sum[c] -= u32::from(row[(i - 2 * radius - 1) * 4 + c]);
                }
            }
            if i >= radius {
                let count = (i + 1).min(w) - i.saturating_sub(2 * radius);
                out[i - radius] = sum.map(|v| (v / count as u32) as u8);
            }
        }
    }

    let mut columns = vec![[0u32; 4]; w];
    for i in 0..h + radius {
        let count = (i + 1).min(h) - i.saturating_sub(2 * radius);
        for (x, sum) in columns.iter_mut().enumerate() {
            for c in 0..4 {
                if i < h {
                    sum[c] += u32::from(horizontal[i * w + x][c]);
                }
                if i > 2 * radius {
                    sum[c] -= u32::from(horizontal[(i - 2 * radius - 1) * w + x][c]);
                }
            }
            if i >= radius {
                let offset = ((i - radius) * w + x) * 4;
                frame.data[offset..offset + 4].copy_from_slice(&sum.map(|v| (v / count as u32) as u8));
            }
        }
    }
    frame.fill_rect(0, 0, w as i32, h as i32, [10, 12, 18, 120], 1.0);
}

#[test]
fn privacy_blurs_edges_in_both_directions() {
    let mut frame = Frame::filled(32, 32, [0, 0, 0, 255]);
    frame.fill_rect(16, 16, 16, 16, [255; 4], 1.0);
    apply_privacy_blur(&mut frame, 0);
    let red = |x, y| frame.pixel(x, y).unwrap()[0];
    assert!(red(0, 0) < red(15, 24) && red(15, 24) < red(16, 24));
    assert!(red(16, 24) < red(31, 31) && red(31, 31) < 150);
    assert_eq!(red(15, 24), red(24, 15));
}

#[test]
fn privacy_handles_empty_and_tiny_frames() {
    for (w, h) in [(0, 0), (1, 1), (1, 64), (64, 1)] {
        let mut frame = Frame::filled(w, h, [255; 4]);
        apply_privacy_blur(&mut frame, u32::MAX);
        assert_eq!(frame.data.len(), (w * h * 4) as usize);
        assert!(frame.data.chunks_exact(4).all(|p| p[0] < 150 && p[3] == 255));
    }
}

/// Sample a viewport from the enlarged canvas without allocating that canvas.
pub fn apply_smart_zoom(frame: &mut Frame, zoom: &flat_core::SmartZoomConfig) {
    if !frame.is_valid() {
        return;
    }
    let Some((width, height, x, y)) = zoom_region((frame.width, frame.height), zoom) else {
        return;
    };
    *frame = frame.cover_resize_region(width, height, x, y, frame.width, frame.height);
}

pub(crate) fn zoom_region(
    size: (u32, u32),
    zoom: &flat_core::SmartZoomConfig,
) -> Option<(u32, u32, u32, u32)> {
    let mut zoom = *zoom;
    zoom.sanitize();
    if !zoom.enabled || zoom.scale <= 1.01 {
        return None;
    }
    let axis = |size: u32, focus: f32| {
        let scaled = (size as f32 * zoom.scale).round() as u32;
        let origin = (focus * scaled as f32 - size as f32 / 2.0)
            .round()
            .clamp(0.0, (scaled - size) as f32) as u32;
        (scaled, origin)
    };
    let (width, x) = axis(size.0, zoom.focus_x);
    let (height, y) = axis(size.1, zoom.focus_y);
    Some((width, height, x, y))
}

pub fn draw_keystroke_hud(frame: &mut Frame, text: &str, cfg: &flat_core::KeystrokeOverlayConfig) {
    draw_keystroke_hud_at(frame, text, cfg, 0);
}

pub fn draw_keystroke_hud_at(
    frame: &mut Frame,
    text: &str,
    cfg: &flat_core::KeystrokeOverlayConfig,
    elapsed_ms: u64,
) {
    draw_scaled_keystroke_hud_at(frame, text, cfg, elapsed_ms, 1.0);
}

pub fn draw_scaled_keystroke_hud_at(
    frame: &mut Frame,
    text: &str,
    cfg: &flat_core::KeystrokeOverlayConfig,
    elapsed_ms: u64,
    effect_scale: f32,
) {
    let duration = u64::from(cfg.fade_ms.clamp(500, 5000));
    if !cfg.enabled || elapsed_ms >= duration || !frame.is_valid() {
        return;
    }
    let text: String = text
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect();
    if text.is_empty() {
        return;
    }
    let opacity = ((duration - elapsed_ms) as f32 * 3.0 / duration as f32).min(1.0);
    // Scale the bitmap glyphs and their layout together in rendered pixels.
    let effect_scale = effect_scale.clamp(0.0, frame.width.max(frame.height) as f32);
    let scaled_px = |px| (px as f32 * effect_scale).round() as u32;
    let inset = scaled_px(12);
    let padding_x = scaled_px(12);
    let padding_y = scaled_px(8);
    let glyph_scale = u32::from(cfg.font_size.clamp(14, 48)).div_ceil(8);
    let scale = fit_text_scale(
        &text,
        frame.width.saturating_sub(2 * (inset + padding_x)),
        scaled_px(glyph_scale).min(frame.width),
    );
    let (tw, th) = frame.text_size(&text, scale);
    let width = tw + 2 * padding_x;
    let height = th + 2 * padding_y;
    let space = frame.width.saturating_sub(width);
    let x = match cfg.position.as_str() {
        "bottom_left" => inset.min(space / 2),
        "bottom_right" => space - inset.min(space / 2),
        _ => space / 2,
    };
    let y = frame.height.saturating_sub(height + inset);
    frame.fill_rounded_rect(
        x as f32,
        y as f32,
        width as f32,
        height as f32,
        9.0 * effect_scale,
        [16, 20, 28, 220],
        opacity,
    );
    frame.draw_text(
        &text,
        (x + padding_x) as i32,
        (y + padding_y) as i32,
        scale,
        [255; 4],
        opacity,
    );
}

#[test]
fn zoom_edges_and_single_pixel() {
    let mut src = Frame::new(6, 6);
    src.set_pixel(0, 0, [1; 4]);
    src.set_pixel(5, 5, [2; 4]);
    let mut zoom = flat_core::SmartZoomConfig {
        enabled: true,
        scale: 1.0,
        ..Default::default()
    };
    let mut frame = src.clone();
    apply_smart_zoom(&mut frame, &zoom);
    assert_eq!(frame, src);
    zoom.scale = 3.0;
    for (focus, pixel, expected) in [(0.0, 2, 1), (1.0, 3, 2)] {
        zoom.focus_x = focus;
        zoom.focus_y = focus;
        let mut frame = src.clone();
        apply_smart_zoom(&mut frame, &zoom);
        assert_eq!(frame.pixel(pixel, pixel), Some([expected; 4]));
        let mut tiny = Frame::filled(1, 1, [7; 4]);
        apply_smart_zoom(&mut tiny, &zoom);
        assert_eq!(tiny.pixel(0, 0), Some([7; 4]));
    }
}

#[test]
fn hud_position_and_expiry() {
    let mut cfg = flat_core::KeystrokeOverlayConfig::default();
    let blank = Frame::new(360, 100);
    let mut frame = blank.clone();
    draw_keystroke_hud(&mut frame, "A", &cfg);
    assert_eq!(frame, blank);
    cfg.enabled = true;
    draw_keystroke_hud_at(&mut frame, "A", &cfg, 5000);
    assert_eq!(frame, blank);
    for (position, x) in [
        ("bottom_left", 32),
        ("bottom_center", 180),
        ("bottom_right", 328),
    ] {
        cfg.position = position.into();
        let mut frame = blank.clone();
        draw_keystroke_hud(&mut frame, "A", &cfg);
        assert!(frame.pixel(x, 60).unwrap()[3] > 0);
        assert!(frame.data.chunks_exact(4).any(|p| p == [255; 4]));
    }
}

#[test]
fn guest_card_and_live_frame() {
    let render = |name: &str, room: &str, frames: &HashMap<String, Frame>| {
        let layer = Layer::new("guest", "source", LayerKind::Guest {
            guest_name: name.into(), room_id: room.into(), invite_url: String::new(),
            audio_enabled: true, muted: false,
        }).with_transform(flat_core::Transform::new(0.0, 0.0, 320.0, 180.0));
        SoftwareRenderer::new().render_canvas(
            &Slide::new("s", "s").with_layers(vec![layer]), (320, 180), (320, 180), false, frames,
        ).unwrap()
    };
    let mut frames = HashMap::new();
    let card = render("Alice", "abc", &frames);
    assert_ne!(card, render("Bob", "abc", &frames));
    assert_ne!(card, render("Alice", "xyz", &frames));
    frames.insert("abc".into(), Frame::filled(4, 4, [255; 4]));
    assert_eq!(render("Alice", "abc", &frames).pixel(100, 60), Some([255; 4]));
}

#[test]
fn widget_draws_clock_and_latest_comment_on_both_canvases() {
    let kind = LayerKind::Widget {
        widget_kind: WidgetKind::Countdown, label: "配信開始".into(), duration_sec: 300,
        running: false, started_at_ms: None, elapsed_ms: 0,
        accent_color: [122, 167, 255, 255], bg_color: [15, 18, 23, 224],
        text_color: [233, 236, 242, 255],
    };
    let layer = Layer::new("w", "widget", kind)
        .with_transform(flat_core::Transform::new(214.0, 80.0, 212.0, 96.0));
    let mut p = Project::new("widgets");
    p.canvas_width = 640;
    p.canvas_height = 360;
    p.slides = vec![Slide::new("s", "slide").with_layers(vec![layer])];
    p.dual_canvas.landscape.width = 640;
    p.dual_canvas.landscape.height = 360;
    p.dual_canvas.portrait.width = 360;
    p.dual_canvas.portrait.height = 640;
    let renderer = SoftwareRenderer::new();
    let has_text = |f: &Frame| f.data.chunks_exact(4).any(|px| px == [233, 236, 242, 255]);
    let clocks = renderer.render_dual(&p, 0).unwrap();
    assert!(has_text(&clocks.landscape) && has_text(&clocks.portrait));
    if let LayerKind::Widget { widget_kind, .. } = &mut p.slides[0].layers[0].kind {
        *widget_kind = WidgetKind::ChatAlert;
    }
    assert!(!has_text(&renderer.render_project(&p, 0).unwrap()));
    p.comments.push(flat_core::CommentItem::new("1", "A", "こんにちは"));
    let first = renderer.render_project(&p, 0).unwrap();
    assert!(has_text(&first));
    p.comments.push(flat_core::CommentItem::new("2", "B", "こんばんは"));
    assert_ne!(first.data, renderer.render_project(&p, 0).unwrap().data);
}
