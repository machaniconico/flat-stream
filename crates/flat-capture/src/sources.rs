use crate::{CaptureError, VideoSource};
use flat_render::Frame;

pub struct ColorBarsSource {
    name: String,
    width: u32,
    height: u32,
    frame_index: u64,
}

impl ColorBarsSource {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            name: "color-bars".to_string(),
            width: width.max(1),
            height: height.max(1),
            frame_index: 0,
        }
    }

    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }
}

impl VideoSource for ColorBarsSource {
    fn name(&self) -> &str {
        &self.name
    }

    fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn capture_frame(&mut self) -> Result<Frame, CaptureError> {
        let w = self.width;
        let h = self.height;
        if w == 0 || h == 0 {
            return Err(CaptureError::InvalidConfig(
                "color bars dimensions must be non-zero".to_string(),
            ));
        }
        let mut frame = Frame::new(w, h);
        let bars: [[u8; 4]; 8] = [
            [235, 235, 235, 255],
            [235, 235, 16, 255],
            [16, 235, 235, 255],
            [16, 235, 16, 255],
            [235, 16, 235, 255],
            [235, 16, 16, 255],
            [16, 16, 235, 255],
            [16, 16, 16, 255],
        ];
        let bar_w = (w as f32 / bars.len() as f32).ceil() as i32;
        for (i, color) in bars.iter().enumerate() {
            frame.fill_rect(i as i32 * bar_w, 0, bar_w, (h as f32 * 0.75) as i32, *color, 1.0);
        }
        let lower_y = (h as f32 * 0.75) as i32;
        frame.fill_rect(
            0,
            lower_y,
            w as i32,
            h as i32 - lower_y,
            [18, 18, 24, 255],
            1.0,
        );
        let block_size = ((w.min(h) / 8).max(4)) as i32;
        let span_x = (w as i32 - block_size).max(1);
        let span_y = ((h as i32 - lower_y) - block_size).max(1);
        let bx = ((self.frame_index as i32 * 7) % span_x).max(0);
        let by = lower_y + ((self.frame_index as i32 * 5) % span_y).max(0);
        frame.fill_rect(bx, by, block_size, block_size, [255, 64, 96, 255], 1.0);
        self.frame_index = self.frame_index.wrapping_add(1);
        Ok(frame)
    }
}

pub struct CameraMockSource {
    name: String,
    width: u32,
    height: u32,
    frame_index: u64,
}

impl CameraMockSource {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            name: "camera-mock".to_string(),
            width: width.max(1),
            height: height.max(1),
            frame_index: 0,
        }
    }

    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }
}

impl VideoSource for CameraMockSource {
    fn name(&self) -> &str {
        &self.name
    }

    fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn capture_frame(&mut self) -> Result<Frame, CaptureError> {
        let w = self.width;
        let h = self.height;
        let mut frame = Frame::new(w, h);
        let shift = ((self.frame_index % 60) as f32 / 60.0) * 20.0;
        for y in 0..h {
            let t = y as f32 / h.max(1) as f32;
            let base = [
                (24.0 + 30.0 * t) as u8,
                (52.0 + 60.0 * t) as u8,
                (46.0 + 40.0 * t) as u8,
                255,
            ];
            frame.fill_rect(0, y as i32, w as i32, 1, base, 1.0);
        }
        let head_r = (w.min(h) as f32 * 0.18).max(4.0);
        let cx = w as f32 * 0.5 + (shift - 10.0) * 0.5;
        let cy = h as f32 * 0.42;
        frame.fill_rounded_rect(
            cx - head_r,
            cy - head_r,
            head_r * 2.0,
            head_r * 2.0,
            head_r,
            [178, 222, 196, 255],
            1.0,
        );
        let body_w = head_r * 2.6;
        let body_h = head_r * 1.8;
        frame.fill_rounded_rect(
            cx - body_w * 0.5,
            cy + head_r * 0.6,
            body_w,
            body_h,
            head_r * 0.6,
            [70, 110, 96, 255],
            1.0,
        );
        let indicator = if self.frame_index & 1 == 0 {
            [255, 60, 60, 255]
        } else {
            [80, 80, 80, 255]
        };
        let dot = (w.min(h) / 24).max(3) as i32;
        frame.fill_rounded_rect(
            8.0,
            8.0,
            dot as f32,
            dot as f32,
            dot as f32 * 0.5,
            indicator,
            1.0,
        );
        self.frame_index = self.frame_index.wrapping_add(1);
        Ok(frame)
    }
}

pub struct ScreenMockSource {
    name: String,
    width: u32,
    height: u32,
    frame_index: u64,
}

impl ScreenMockSource {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            name: "screen-mock".to_string(),
            width: width.max(1),
            height: height.max(1),
            frame_index: 0,
        }
    }

    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }
}

impl VideoSource for ScreenMockSource {
    fn name(&self) -> &str {
        &self.name
    }

    fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn capture_frame(&mut self) -> Result<Frame, CaptureError> {
        let w = self.width;
        let h = self.height;
        let mut frame = Frame::filled(w, h, [24, 26, 36, 255]);
        let taskbar_h = ((h as f32) * 0.08).max(8.0) as i32;
        frame.fill_rect(
            0,
            h as i32 - taskbar_h,
            w as i32,
            taskbar_h,
            [16, 18, 26, 255],
            1.0,
        );
        let win_x = (w as f32 * 0.08) as i32;
        let win_y = (h as f32 * 0.1) as i32;
        let win_w = (w as f32 * 0.56) as i32;
        let win_h = (h as f32 * 0.58) as i32;
        frame.fill_rounded_rect(
            win_x as f32,
            win_y as f32,
            win_w as f32,
            win_h as f32,
            8.0,
            [48, 54, 74, 255],
            1.0,
        );
        let title_h = (win_h / 8).max(6);
        frame.fill_rect(win_x, win_y, win_w, title_h, [70, 82, 112, 255], 1.0);
        let line_count = (win_h / 14).max(1);
        for i in 0..line_count {
            let ly = win_y + title_h + 8 + i * 12;
            if ly > win_y + win_h - 6 {
                break;
            }
            let line_w = ((win_w - 24) as f32 * (0.9 - (i % 4) as f32 * 0.15)) as i32;
            frame.fill_rect(win_x + 12, ly, line_w.max(4), 3, [120, 140, 180, 180], 0.8);
        }
        let side_x = win_x + win_w + (w as f32 * 0.04) as i32;
        let side_w = ((w as i32) - side_x - win_x).max(8);
        frame.fill_rounded_rect(
            side_x as f32,
            win_y as f32,
            side_w as f32,
            win_h as f32 * 0.45,
            6.0,
            [40, 72, 66, 255],
            1.0,
        );
        let cursor_x = (w as i32 - 24).max(0)
            - ((self.frame_index as i32 * 4) % (w as i32 / 2 + 1).max(1));
        let cursor_y = (h as i32 - taskbar_h - 20)
            - ((self.frame_index as i32 * 3) % (h as i32 / 2 + 1).max(1));
        let cursor_size = (w.min(h) / 32).clamp(3, 10) as i32;
        frame.fill_rect(
            cursor_x,
            cursor_y,
            cursor_size,
            cursor_size,
            [245, 245, 250, 255],
            1.0,
        );
        self.frame_index = self.frame_index.wrapping_add(1);
        Ok(frame)
    }
}
