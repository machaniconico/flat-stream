use crate::finite_or;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
        .sanitized()
    }

    pub fn sanitized(mut self) -> Self {
        self.x = finite_or(self.x, 0.0);
        self.y = finite_or(self.y, 0.0);
        self.width = finite_or(self.width, 0.0).max(0.0);
        self.height = finite_or(self.height, 0.0).max(0.0);
        self
    }

    pub fn center_x(&self) -> f32 {
        self.x + self.width * 0.5
    }

    pub fn center_y(&self) -> f32 {
        self.y + self.height * 0.5
    }

    pub fn right(&self) -> f32 {
        self.x + self.width
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.height
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SnapGuides {
    pub vertical: Vec<f32>,
    pub horizontal: Vec<f32>,
}

impl SnapGuides {
    pub fn new(vertical: Vec<f32>, horizontal: Vec<f32>) -> Self {
        Self {
            vertical,
            horizontal,
        }
    }

    pub fn for_canvas(width: f32, height: f32) -> Self {
        let w = finite_or(width, 0.0).max(0.0);
        let h = finite_or(height, 0.0).max(0.0);
        Self {
            vertical: vec![0.0, w * 0.5, w],
            horizontal: vec![0.0, h * 0.5, h],
        }
    }

    pub fn add_canvas_guides(&mut self, width: f32, height: f32) {
        let w = finite_or(width, 0.0).max(0.0);
        let h = finite_or(height, 0.0).max(0.0);
        self.vertical.extend([0.0, w * 0.5, w]);
        self.horizontal.extend([0.0, h * 0.5, h]);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SnapResult {
    pub x: f32,
    pub y: f32,
    pub snapped_x: bool,
    pub snapped_y: bool,
    pub guide_x: Option<f32>,
    pub guide_y: Option<f32>,
    pub width: f32,
    pub height: f32,
}

impl SnapResult {
    pub fn rect(&self) -> Rect {
        Rect {
            x: self.x,
            y: self.y,
            width: self.width,
            height: self.height,
        }
    }
}

fn snap_axis(position: f32, size: f32, guides: &[f32], threshold: f32) -> (f32, bool, Option<f32>) {
    let edges = [position, position + size * 0.5, position + size];
    let mut best_delta = f32::INFINITY;
    let mut best_guide: Option<f32> = None;
    for guide in guides {
        if !guide.is_finite() {
            continue;
        }
        for edge in edges {
            let delta = *guide - edge;
            if delta.abs() <= threshold && delta.abs() < best_delta.abs() {
                best_delta = delta;
                best_guide = Some(*guide);
            }
        }
    }
    match best_guide {
        Some(guide) => (position + best_delta, true, Some(guide)),
        None => (position, false, None),
    }
}

/// Snaps a rectangle's left/center/right and top/middle/bottom edges to the
/// nearest guide within `threshold` pixels.
pub fn snap_rect(rect: Rect, guides: &SnapGuides, threshold: f32) -> SnapResult {
    let rect = rect.sanitized();
    let threshold = finite_or(threshold, 0.0).max(0.0);
    if threshold <= 0.0 {
        return SnapResult {
            x: rect.x,
            y: rect.y,
            snapped_x: false,
            snapped_y: false,
            guide_x: None,
            guide_y: None,
            width: rect.width,
            height: rect.height,
        };
    }
    let (x, snapped_x, guide_x) =
        snap_axis(rect.x, rect.width, &guides.vertical, threshold);
    let (y, snapped_y, guide_y) =
        snap_axis(rect.y, rect.height, &guides.horizontal, threshold);
    SnapResult {
        x,
        y,
        snapped_x,
        snapped_y,
        guide_x,
        guide_y,
        width: rect.width,
        height: rect.height,
    }
}

/// Convenience helper: snaps against the canvas edges and center line.
pub fn snap_rect_to_canvas(
    rect: Rect,
    canvas_width: f32,
    canvas_height: f32,
    threshold: f32,
) -> SnapResult {
    let guides = SnapGuides::for_canvas(canvas_width, canvas_height);
    snap_rect(rect, &guides, threshold)
}
