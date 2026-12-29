use crate::font::{glyph_rows, text_height, text_width};
use crate::RenderError;
use image::ExtendedColorType;

pub const GUEST_FRAME_MAX_WIDTH: u32 = 1920;
pub const GUEST_FRAME_MAX_HEIGHT: u32 = 1080;

// 出力キャンバスの上限と判定、色の解析は flat-core が唯一の基準(録画/配信設定の検証・Magic Move と同じ値を使う)
pub use flat_core::{
    canvas_size_supported, parse_color, MAX_CANVAS_LONG_SIDE, MAX_CANVAS_SHORT_SIDE,
};
/// ぼかし対象バッファの一辺の上限。超えるバッファはぼかさない
pub const MAX_BLUR_DIM: u32 = 16_384;
/// ぼかし対象バッファのピクセル数の上限(8192x8192)。
/// 出力キャンバス上限 + ぼかし・影の余白を十分に含み、超えるバッファはぼかさない
pub const MAX_BLUR_PIXELS: u64 = 8192 * 8192;
/// ぼかし半径の上限(テンポラリのリングバッファ行数 = カーネル幅 を有界にする)
pub const MAX_BLUR_RADIUS: u32 = 256;

/// ぼかし対象バッファの大きさが上限内か
fn blur_size_supported(width: u32, height: u32) -> bool {
    width <= MAX_BLUR_DIM
        && height <= MAX_BLUR_DIM
        && width as u64 * height as u64 <= MAX_BLUR_PIXELS
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl Frame {
    pub fn new(width: u32, height: u32) -> Self {
        let len = width as usize * height as usize * 4;
        Self {
            width,
            height,
            data: vec![0; len],
        }
    }

    pub fn from_rgba(width: u32, height: u32, data: Vec<u8>) -> Result<Self, RenderError> {
        let expected = width as usize * height as usize * 4;
        if data.len() != expected {
            return Err(RenderError::InvalidFrameData {
                expected,
                actual: data.len(),
            });
        }
        Ok(Self {
            width,
            height,
            data,
        })
    }

    /// Decode a local PNG or JPEG with bounded dimensions and decoder allocations.
    pub fn decode_still(path: impl AsRef<std::path::Path>) -> Option<Self> {
        let path = path.as_ref();
        if !path.is_file() {
            return None;
        }
        let mut reader = image::ImageReader::open(path).ok()?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(MAX_CANVAS_LONG_SIDE);
        limits.max_image_height = Some(MAX_CANVAS_LONG_SIDE);
        limits.max_alloc = Some(128 * 1024 * 1024);
        reader.limits(limits);
        let rgba = reader.decode().ok()?.into_rgba8();
        Self::from_rgba(rgba.width(), rgba.height(), rgba.into_raw()).ok()
    }

    pub fn filled(width: u32, height: u32, color: [u8; 4]) -> Self {
        let mut frame = Self::new(width, height);
        frame.fill(color);
        frame
    }

    pub fn is_valid(&self) -> bool {
        self.width > 0
            && self.height > 0
            && (self.width as usize)
                .checked_mul(self.height as usize)
                .and_then(|pixels| pixels.checked_mul(4))
                == Some(self.data.len())
    }

    pub fn fill(&mut self, color: [u8; 4]) {
        for chunk in self.data.chunks_exact_mut(4) {
            chunk.copy_from_slice(&color);
        }
    }

    pub fn pixel(&self, x: impl Into<i64>, y: impl Into<i64>) -> Option<[u8; 4]> {
        let (x, y) = (x.into(), y.into());
        if x < 0 || y < 0 || x >= self.width as i64 || y >= self.height as i64 {
            return None;
        }
        let idx = ((y as u32 * self.width + x as u32) * 4) as usize;
        Some([
            self.data[idx],
            self.data[idx + 1],
            self.data[idx + 2],
            self.data[idx + 3],
        ])
    }

    pub fn set_pixel(&mut self, x: impl Into<i64>, y: impl Into<i64>, color: [u8; 4]) {
        let (x, y) = (x.into(), y.into());
        if x < 0 || y < 0 || x >= self.width as i64 || y >= self.height as i64 {
            return;
        }
        let idx = ((y as u32 * self.width + x as u32) * 4) as usize;
        self.data[idx..idx + 4].copy_from_slice(&color);
    }

    pub fn blend_pixel(&mut self, x: i32, y: i32, color: [u8; 4], opacity: f32) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return;
        }
        let opacity = if opacity.is_finite() {
            opacity.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let src_a = (color[3] as f32 / 255.0) * opacity;
        if src_a <= 0.0 {
            return;
        }
        let idx = ((y as u32 * self.width + x as u32) * 4) as usize;
        let dst = [
            self.data[idx] as f32,
            self.data[idx + 1] as f32,
            self.data[idx + 2] as f32,
            self.data[idx + 3] as f32 / 255.0,
        ];
        let out_a = src_a + dst[3] * (1.0 - src_a);
        if out_a <= f32::EPSILON {
            return;
        }
        let src_rgb = [
            color[0] as f32 / 255.0,
            color[1] as f32 / 255.0,
            color[2] as f32 / 255.0,
        ];
        for c in 0..3 {
            let value = (src_rgb[c] * src_a + (dst[c] / 255.0) * dst[3] * (1.0 - src_a)) / out_a;
            self.data[idx + c] = (value.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
        self.data[idx + 3] = (out_a.clamp(0.0, 1.0) * 255.0).round() as u8;
    }

    pub fn fill_rect(&mut self, x: i32, y: i32, width: i32, height: i32, color: [u8; 4], opacity: f32) {
        if width <= 0 || height <= 0 {
            return;
        }
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + width).min(self.width as i32);
        let y1 = (y + height).min(self.height as i32);
        for py in y0..y1 {
            for px in x0..x1 {
                self.blend_pixel(px, py, color, opacity);
            }
        }
    }

    #[allow(clippy::too_many_arguments)] // Preserve the public drawing API.
    pub fn fill_rounded_rect(
        &mut self,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        radius: f32,
        color: [u8; 4],
        opacity: f32,
    ) {
        if !(width.is_finite() && height.is_finite() && x.is_finite() && y.is_finite()) {
            return;
        }
        if width <= 0.0 || height <= 0.0 {
            return;
        }
        let radius = if radius.is_finite() {
            radius.clamp(0.0, width.min(height) * 0.5)
        } else {
            0.0
        };
        // バッファ外の画素は blend_pixel が捨てるので、走査範囲もバッファ内に絞る(結果は同じ)
        let x0 = (x.floor() as i32).max(0);
        let y0 = (y.floor() as i32).max(0);
        let x1 = ((x + width).ceil() as i32).min(self.width as i32);
        let y1 = ((y + height).ceil() as i32).min(self.height as i32);
        for py in y0..y1 {
            for px in x0..x1 {
                let cx = px as f32 + 0.5;
                let cy = py as f32 + 0.5;
                let coverage = if radius > 0.0 {
                    let hw = width * 0.5;
                    let hh = height * 0.5;
                    let ccx = x + hw;
                    let ccy = y + hh;
                    let qx = (cx - ccx).abs() - (hw - radius);
                    let qy = (cy - ccy).abs() - (hh - radius);
                    let ox = qx.max(0.0);
                    let oy = qy.max(0.0);
                    if ox == 0.0 && oy == 0.0 {
                        1.0
                    } else {
                        let dist = (ox * ox + oy * oy).sqrt() - radius;
                        (0.5 - dist).clamp(0.0, 1.0)
                    }
                } else {
                    let ox = (x - cx).max(cx - (x + width));
                    let oy = (y - cy).max(cy - (y + height));
                    if ox <= 0.0 && oy <= 0.0 {
                        1.0
                    } else {
                        (0.5 - ox.max(oy)).clamp(0.0, 1.0)
                    }
                };
                if coverage > 0.0 {
                    self.blend_pixel(px, py, color, opacity * coverage);
                }
            }
        }
    }

    pub fn apply_rounded_mask(&mut self, radius: f32) {
        self.apply_rounded_mask_region(radius, self.width, self.height, 0, 0);
    }

    /// `full_width x full_height` の角丸マスクのうち、原点 `(x0, y0)` からこのフレームの
    /// 大きさぶんの部分矩形だけを適用する(画面外にはみ出す巨大レイヤーのクリップ描画用)。
    pub fn apply_rounded_mask_region(
        &mut self,
        radius: f32,
        full_width: u32,
        full_height: u32,
        x0: u32,
        y0: u32,
    ) {
        if radius <= 0.0 || !radius.is_finite() || self.width == 0 || self.height == 0 {
            return;
        }
        let width = full_width as f32;
        let height = full_height as f32;
        let radius = radius.clamp(0.0, width.min(height) * 0.5);
        if radius <= 0.0 {
            return;
        }
        let hw = width * 0.5;
        let hh = height * 0.5;
        for py in 0..self.height {
            for px in 0..self.width {
                let cx = (x0 as u64 + px as u64) as f32 + 0.5;
                let cy = (y0 as u64 + py as u64) as f32 + 0.5;
                let qx = (cx - hw).abs() - (hw - radius);
                let qy = (cy - hh).abs() - (hh - radius);
                let ox = qx.max(0.0);
                let oy = qy.max(0.0);
                let coverage = if ox == 0.0 && oy == 0.0 {
                    1.0
                } else {
                    let dist = (ox * ox + oy * oy).sqrt() - radius;
                    (0.5 - dist).clamp(0.0, 1.0)
                };
                let idx = ((py * self.width + px) * 4) as usize;
                let alpha = self.data[idx + 3] as f32 * coverage;
                self.data[idx + 3] = alpha.round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    pub fn composite(&mut self, src: &Frame, dest_x: i32, dest_y: i32, opacity: f32) {
        let opacity = if opacity.is_finite() {
            opacity.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if opacity <= 0.0 || !src.is_valid() {
            return;
        }
        for sy in 0..src.height as i32 {
            let dy = dest_y + sy;
            if dy < 0 || dy >= self.height as i32 {
                continue;
            }
            for sx in 0..src.width as i32 {
                let dx = dest_x + sx;
                if dx < 0 || dx >= self.width as i32 {
                    continue;
                }
                let sidx = ((sy as u32 * src.width + sx as u32) * 4) as usize;
                let color = [
                    src.data[sidx],
                    src.data[sidx + 1],
                    src.data[sidx + 2],
                    src.data[sidx + 3],
                ];
                if color[3] > 0 {
                    self.blend_pixel(dx, dy, color, opacity);
                }
            }
        }
    }

    fn blur_channels(&mut self, radius: u32, gaussian: bool) {
        if radius == 0 || !self.is_valid() {
            return;
        }
        // 上限を超える巨大バッファはぼかさずそのまま返す(panic も巨大確保もしない)。
        // テンポラリは最大 (2*kr+1) 行 x 幅 x 16 バイト(kr <= 1.5 * MAX_BLUR_RADIUS)なので、
        // 一辺の上限と合わせて確保量は数百 MiB 未満に収まる
        if !blur_size_supported(self.width, self.height) {
            return;
        }
        let max_radius = (self.width.min(self.height) / 2).clamp(1, MAX_BLUR_RADIUS);
        let radius = radius.min(max_radius);
        let w = self.width as usize;
        let h = self.height as usize;

        let kernel: Vec<f32> = if gaussian {
            let sigma = (radius as f32 * 0.5).max(0.5);
            let kr = (3.0 * sigma).ceil() as i32;
            let mut weights = Vec::with_capacity((kr * 2 + 1) as usize);
            let mut sum = 0.0f32;
            for i in -kr..=kr {
                let v = (-(i * i) as f32 / (2.0 * sigma * sigma)).exp();
                weights.push(v);
                sum += v;
            }
            for v in &mut weights {
                *v /= sum;
            }
            weights
        } else {
            vec![1.0 / (radius as f32 * 2.0 + 1.0); radius as usize * 2 + 1]
        };
        let kr = (kernel.len() / 2) as i32;

        // 行方向のスライディングウィンドウ。水平ぼかし済みの行を最大 (2*kr+1) 行だけリングバッファに持ち、
        // 出力行 y に必要な行 [y-kr, y+kr] が揃ったら垂直方向を畳み込んで書き戻す。
        // 画像全体の f32 テンポラリは持たない(テンポラリは 1 行 + カーネル幅の行数、kr は MAX_BLUR_RADIUS で上限)。
        // 加算順・係数は旧実装(全体バッファ版)と同じなので結果はビット単位で一致する
        let ring_len = (kr as usize * 2 + 1).min(h);
        let mut src_row = vec![0f32; w * 4];
        let mut ring = vec![0f32; ring_len * w * 4];
        let mut computed = 0usize;
        for y in 0..h {
            let need = (y + kr as usize).min(h - 1);
            // 行 computed..=need はまだ書き戻していない(書き戻しは y 未満のみ)ので元の画素を読める
            while computed <= need {
                let row = &self.data[computed * w * 4..(computed + 1) * w * 4];
                for x in 0..w {
                    let a = row[x * 4 + 3] as f32 / 255.0;
                    src_row[x * 4] = row[x * 4] as f32 / 255.0 * a;
                    src_row[x * 4 + 1] = row[x * 4 + 1] as f32 / 255.0 * a;
                    src_row[x * 4 + 2] = row[x * 4 + 2] as f32 / 255.0 * a;
                    src_row[x * 4 + 3] = a;
                }
                let slot = (computed % ring_len) * w * 4;
                for x in 0..w {
                    let mut acc = [0f32; 4];
                    for (ki, weight) in kernel.iter().enumerate() {
                        let sample_x = (x as i32 + ki as i32 - kr).clamp(0, w as i32 - 1) as usize;
                        let idx = sample_x * 4;
                        for c in 0..4 {
                            acc[c] += src_row[idx + c] * weight;
                        }
                    }
                    ring[slot + x * 4..slot + x * 4 + 4].copy_from_slice(&acc);
                }
                computed += 1;
            }
            for x in 0..w {
                let mut acc = [0f32; 4];
                for (ki, weight) in kernel.iter().enumerate() {
                    let sample_y = (y as i32 + ki as i32 - kr).clamp(0, h as i32 - 1) as usize;
                    let idx = (sample_y % ring_len) * w * 4 + x * 4;
                    for c in 0..4 {
                        acc[c] += ring[idx + c] * weight;
                    }
                }
                let a = acc[3].clamp(0.0, 1.0);
                let idx = (y * w + x) * 4;
                if a > 1e-6 {
                    self.data[idx] = ((acc[0] / a).clamp(0.0, 1.0) * 255.0).round() as u8;
                    self.data[idx + 1] = ((acc[1] / a).clamp(0.0, 1.0) * 255.0).round() as u8;
                    self.data[idx + 2] = ((acc[2] / a).clamp(0.0, 1.0) * 255.0).round() as u8;
                    self.data[idx + 3] = (a * 255.0).round() as u8;
                } else {
                    self.data[idx..idx + 4].copy_from_slice(&[0, 0, 0, 0]);
                }
            }
        }
    }

    pub fn box_blur(&mut self, radius: u32) {
        self.blur_channels(radius, false);
    }

    pub fn gaussian_blur(&mut self, radius: u32) {
        self.blur_channels(radius, true);
    }

    pub fn draw_text(
        &mut self,
        text: &str,
        x: i32,
        y: i32,
        scale: u32,
        color: [u8; 4],
        opacity: f32,
    ) {
        let scale = scale.max(1) as i32;
        let mut cursor_y = y;
        for line in text.split('\n') {
            let mut cursor_x = x;
            for ch in line.chars() {
                let rows = glyph_rows(ch);
                for (row_idx, row) in rows.iter().enumerate() {
                    for col in 0..5 {
                        if (row >> (4 - col)) & 1 != 0 {
                            for sy in 0..scale {
                                for sx in 0..scale {
                                    let px = cursor_x + col * scale + sx;
                                    let py = cursor_y + row_idx as i32 * scale + sy;
                                    self.blend_pixel(px, py, color, opacity);
                                }
                            }
                        }
                    }
                }
                cursor_x += 6 * scale;
            }
            cursor_y += 8 * scale;
        }
    }

    pub fn text_size(&self, text: &str, scale: u32) -> (u32, u32) {
        (text_width(text, scale), text_height(text, scale))
    }

    pub fn encode_png(&self) -> Result<Vec<u8>, RenderError> {
        if !self.is_valid() {
            return Err(RenderError::InvalidDimensions {
                width: self.width,
                height: self.height,
            });
        }
        let mut buf = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut buf, self.width, self.height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder
                .write_header()
                .map_err(|e| RenderError::Png(e.to_string()))?;
            writer
                .write_image_data(&self.data)
                .map_err(|e| RenderError::Png(e.to_string()))?;
            writer
                .finish()
                .map_err(|e| RenderError::Png(e.to_string()))?;
        }
        Ok(buf)
    }

    pub fn decode_guest_jpeg(bytes: &[u8]) -> Result<Self, image::ImageError> {
        let mut reader = image::ImageReader::with_format(
            std::io::Cursor::new(bytes), image::ImageFormat::Jpeg,
        );
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(GUEST_FRAME_MAX_WIDTH);
        limits.max_image_height = Some(GUEST_FRAME_MAX_HEIGHT);
        limits.max_alloc = Some(32 * 1024 * 1024);
        reader.limits(limits);
        let rgba = reader.decode()?.into_rgba8();
        Ok(Self { width: rgba.width(), height: rgba.height(), data: rgba.into_raw() })
    }

    pub fn encode_jpeg(&self, quality: u8) -> Result<Vec<u8>, RenderError> {
        if !self.is_valid() {
            return Err(RenderError::InvalidDimensions {
                width: self.width,
                height: self.height,
            });
        }
        let mut rgb = Vec::with_capacity(self.width as usize * self.height as usize * 3);
        for chunk in self.data.chunks_exact(4) {
            let a = chunk[3] as f32 / 255.0;
            rgb.push((chunk[0] as f32 * a).round() as u8);
            rgb.push((chunk[1] as f32 * a).round() as u8);
            rgb.push((chunk[2] as f32 * a).round() as u8);
        }
        let mut buf = Vec::new();
        let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, quality);
        encoder
            .encode(&rgb, self.width, self.height, ExtendedColorType::Rgb8)
            .map_err(|e| RenderError::Jpeg(e.to_string()))?;
        Ok(buf)
    }

    pub fn save_png(&self, path: impl AsRef<std::path::Path>) -> Result<(), RenderError> {
        let bytes = self.encode_png()?;
        std::fs::write(path, bytes)?;
        Ok(())
    }

    pub fn save_jpeg(
        &self,
        path: impl AsRef<std::path::Path>,
        quality: u8,
    ) -> Result<(), RenderError> {
        let bytes = self.encode_jpeg(quality)?;
        std::fs::write(path, bytes)?;
        Ok(())
    }

    /// Resizes the frame to cover `target_width x target_height` preserving
    /// aspect ratio and center-cropping the overflow (used for 9:16 reframe).
    pub fn cover_resize(&self, target_width: u32, target_height: u32) -> Frame {
        self.cover_resize_region(target_width, target_height, 0, 0, target_width, target_height)
    }

    /// `cover_resize(target_width, target_height)` の結果のうち、原点 `(x0, y0)`・
    /// 大きさ `width x height` の部分矩形だけを標本化する(全体サイズのバッファは確保しない)。
    pub fn cover_resize_region(
        &self,
        target_width: u32,
        target_height: u32,
        x0: u32,
        y0: u32,
        width: u32,
        height: u32,
    ) -> Frame {
        if !self.is_valid() || target_width == 0 || target_height == 0 {
            return Frame::new(width, height);
        }
        let sw = self.width as f32;
        let sh = self.height as f32;
        let tw = target_width as f32;
        let th = target_height as f32;
        let scale = (tw / sw).max(th / sh);
        let vis_w = tw / scale;
        let vis_h = th / scale;
        let offset_x = (sw - vis_w) * 0.5;
        let offset_y = (sh - vis_h) * 0.5;
        let mut out = Frame::new(width, height);
        for y in 0..height {
            for x in 0..width {
                let gx = x0 as u64 + x as u64;
                let gy = y0 as u64 + y as u64;
                let sx = offset_x + (gx as f32 + 0.5) / tw * vis_w;
                let sy = offset_y + (gy as f32 + 0.5) / th * vis_h;
                let ix = (sx.floor() as i32).clamp(0, self.width as i32 - 1) as u32;
                let iy = (sy.floor() as i32).clamp(0, self.height as i32 - 1) as u32;
                if let Some(px) = self.pixel(ix as i32, iy as i32) {
                    let idx = ((y * width + x) * 4) as usize;
                    out.data[idx..idx + 4].copy_from_slice(&px);
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_ascii_hex_color_falls_back_to_black() {
        assert_eq!(parse_color("#日本"), [0, 0, 0, 255]);
        assert_eq!(parse_color("#日本ff"), [0, 0, 0, 255]);
        assert_eq!(parse_color(" #12345678 "), [0x12, 0x34, 0x56, 0x78]);
    }

    /// 旧実装(画像全体の f32 バッファ 3 本)をそのまま写したナイーブ参照実装
    fn naive_blur(frame: &mut Frame, radius: u32, gaussian: bool) {
        if radius == 0 || !frame.is_valid() {
            return;
        }
        let max_radius = (frame.width.min(frame.height) / 2).max(1);
        let radius = radius.min(max_radius);
        let w = frame.width as usize;
        let h = frame.height as usize;
        let mut src = vec![0f32; w * h * 4];
        for i in 0..w * h {
            let a = frame.data[i * 4 + 3] as f32 / 255.0;
            src[i * 4] = frame.data[i * 4] as f32 / 255.0 * a;
            src[i * 4 + 1] = frame.data[i * 4 + 1] as f32 / 255.0 * a;
            src[i * 4 + 2] = frame.data[i * 4 + 2] as f32 / 255.0 * a;
            src[i * 4 + 3] = a;
        }
        let kernel: Vec<f32> = if gaussian {
            let sigma = (radius as f32 * 0.5).max(0.5);
            let kr = (3.0 * sigma).ceil() as i32;
            let mut weights = Vec::new();
            let mut sum = 0.0f32;
            for i in -kr..=kr {
                let v = (-(i * i) as f32 / (2.0 * sigma * sigma)).exp();
                weights.push(v);
                sum += v;
            }
            for v in &mut weights {
                *v /= sum;
            }
            weights
        } else {
            vec![1.0 / (radius as f32 * 2.0 + 1.0); radius as usize * 2 + 1]
        };
        let kr = (kernel.len() / 2) as i32;
        let mut temp = vec![0f32; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let mut acc = [0f32; 4];
                for (ki, weight) in kernel.iter().enumerate() {
                    let sx = (x as i32 + ki as i32 - kr).clamp(0, w as i32 - 1) as usize;
                    for c in 0..4 {
                        acc[c] += src[(y * w + sx) * 4 + c] * weight;
                    }
                }
                temp[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&acc);
            }
        }
        let mut out = vec![0f32; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let mut acc = [0f32; 4];
                for (ki, weight) in kernel.iter().enumerate() {
                    let sy = (y as i32 + ki as i32 - kr).clamp(0, h as i32 - 1) as usize;
                    for c in 0..4 {
                        acc[c] += temp[(sy * w + x) * 4 + c] * weight;
                    }
                }
                out[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&acc);
            }
        }
        for i in 0..w * h {
            let a = out[i * 4 + 3].clamp(0.0, 1.0);
            let idx = i * 4;
            if a > 1e-6 {
                for c in 0..3 {
                    frame.data[idx + c] = ((out[idx + c] / a).clamp(0.0, 1.0) * 255.0).round() as u8;
                }
                frame.data[idx + 3] = (a * 255.0).round() as u8;
            } else {
                frame.data[idx..idx + 4].copy_from_slice(&[0, 0, 0, 0]);
            }
        }
    }

    #[test]
    fn sliding_window_blur_matches_naive_reference() {
        // 決定的な疑似乱数(LCG)で透明画素・半透明画素を混ぜた小さな画像を作る
        let mut seed = 0x1234_5678u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 24) as u8
        };
        for (w, h) in [(1, 1), (2, 3), (7, 5), (13, 9), (3, 17), (32, 24)] {
            let data: Vec<u8> = (0..w * h * 4)
                .map(|i| {
                    let v = next();
                    // 1/4 程度は完全透明にする
                    if i % 4 == 3 && v < 64 {
                        0
                    } else {
                        v
                    }
                })
                .collect();
            let base = Frame::from_rgba(w, h, data).unwrap();
            for radius in [1, 2, 3, 5, 8, 40] {
                for gaussian in [false, true] {
                    let mut expected = base.clone();
                    naive_blur(&mut expected, radius, gaussian);
                    let mut actual = base.clone();
                    actual.blur_channels(radius, gaussian);
                    assert_eq!(
                        actual.data, expected.data,
                        "{w}x{h} radius={radius} gaussian={gaussian}"
                    );
                }
            }
        }
    }

    #[test]
    fn oversized_blur_buffer_is_skipped_without_panic() {
        assert!(blur_size_supported(MAX_BLUR_DIM, 1));
        assert!(blur_size_supported(8192, 8192));
        assert!(!blur_size_supported(MAX_BLUR_DIM + 1, 1));
        assert!(!blur_size_supported(1, MAX_BLUR_DIM + 1));
        // 一辺は上限内でもピクセル数が上限を超えるものは拒否(16384x16384 で 12GiB 確保していた旧経路)
        assert!(!blur_size_supported(MAX_BLUR_DIM, MAX_BLUR_DIM));
        assert!(!blur_size_supported(8192, 8193));
        // 上限超えのバッファはぼかさずそのまま残る(panic しない)
        let mut frame = Frame::new(MAX_BLUR_DIM + 1, 1);
        frame.set_pixel(100, 0, [255, 0, 0, 255]);
        let before = frame.clone();
        frame.gaussian_blur(8);
        frame.box_blur(8);
        assert_eq!(frame, before);
    }

    #[test]
    fn canvas_size_limit_is_orientation_agnostic() {
        assert!(canvas_size_supported(7680, 4320));
        assert!(canvas_size_supported(4320, 7680));
        assert!(canvas_size_supported(1, 1));
        assert!(!canvas_size_supported(0, 1));
        assert!(!canvas_size_supported(7681, 100));
        assert!(!canvas_size_supported(100, 7681));
        assert!(!canvas_size_supported(4321, 4321));
        assert!(!canvas_size_supported(16_384, 16_384));
    }
    #[test]
    fn guest_jpeg_accepts_all_profiles() {
        for (w, h) in [(640, 360), (1280, 720), (1920, 1080)] {
            let jpeg = Frame::filled(w, h, [255; 4]).encode_jpeg(80).unwrap();
            let frame = Frame::decode_guest_jpeg(&jpeg).unwrap();
            assert_eq!((frame.width, frame.height), (w, h));
        }
    }

    fn guest_header(w: u16, h: u16) -> Vec<u8> {
        let mut jpeg = Frame::filled(8, 8, [255; 4]).encode_jpeg(80).unwrap();
        let pos = jpeg.windows(2).position(|v| v == [0xff, 0xc0]).unwrap();
        jpeg[pos + 5..pos + 7].copy_from_slice(&h.to_be_bytes());
        jpeg[pos + 7..pos + 9].copy_from_slice(&w.to_be_bytes());
        jpeg
    }

    #[test]
    fn guest_jpeg_rejects_one_pixel_over_limit() {
        for (w, h) in [(1921, 1080), (1920, 1081), (1080, 1920)] {
            assert!(matches!(
                Frame::decode_guest_jpeg(&guest_header(w, h)),
                Err(image::ImageError::Limits(_))
            ));
        }
    }

    #[test]
    fn guest_jpeg_rejects_non_jpeg_and_huge_header() {
        let png = Frame::filled(8, 8, [255; 4]).encode_png().unwrap();
        for data in [png, vec![], guest_header(65535, 65535)] {
            assert!(Frame::decode_guest_jpeg(&data).is_err());
        }
    }
}
