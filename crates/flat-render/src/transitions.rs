//! Both inputs have been validated and fitted to the same canvas by composite_transition.
use crate::Frame;
use flat_core::TransitionKind::{self, *};
use std::f64::consts::TAU;

// Return the band containing the pixel, and its centre relative to that band.
fn band(pos: usize, size: usize) -> (usize, f64) {
    let n = size.min(8);
    let i = ((pos + 1) * n - 1) / size;
    let start = i * size / n;
    let end = (i + 1) * size / n;
    (i, ((pos - start) as f64 + 0.5) / (end - start) as f64)
}

// Precompute inverse mappings once per axis, including the two nearest-neighbour
// passes (downsample then expand) for mosaic.
fn samples(size: usize, scale: f64, block: f64) -> Vec<usize> {
    let extent = size as f64;
    let cells = (extent / block).ceil();
    (0..size)
        .map(|i| {
            let center = i as f64 + 0.5;
            let src = if block > 1.0 {
                ((center * cells / extent).floor() + 0.5) * extent / cells
            } else {
                (center - extent / 2.0) / scale + extent / 2.0
            };
            (src as usize).min(size - 1)
        })
        .collect()
}

fn blend(dst: &mut [u8], a: &[u8], b: &[u8], p: f64, white: f64) {
    // Accumulate premultiplied values, then return straight RGBA, rounding once.
    let wa = (1.0 - p) * (1.0 - white) * f64::from(a[3]);
    let wb = p * (1.0 - white) * f64::from(b[3]);
    let alpha = wa + wb + white * 255.0;
    if alpha == 0.0 {
        dst.fill(0);
        return;
    }
    for c in 0..3 {
        dst[c] = ((wa * f64::from(a[c]) + wb * f64::from(b[c]) + white * 255.0 * 255.0) / alpha)
            .round() as u8;
    }
    dst[3] = alpha.round() as u8;
}

pub(super) fn apply(out: &mut Frame, a: &Frame, b: &Frame, kind: TransitionKind, p: f64) {
    let (w, h) = (a.width as usize, a.height as usize);
    let (width, height) = (w as f64, h as f64);
    let q = 1.0 - (2.0 * p - 1.0).abs();
    if matches!(kind, ZoomIn | ZoomOut | CrossZoom | Pixelate | Flash) {
        let block = if kind == Pixelate {
            1.0 + ((width.min(height) / 24.0).max(1.0) - 1.0) * q
        } else {
            1.0
        };
        let sa = if matches!(kind, ZoomIn | CrossZoom) {
            1.0 + 0.6 * p
        } else {
            1.0
        };
        let sb = if matches!(kind, ZoomOut | CrossZoom) {
            1.0 + 0.6 * (1.0 - p)
        } else {
            1.0
        };
        let white = if kind == Flash { 0.3 * q * q } else { 0.0 };
        let (ax, ay) = (samples(w, sa, block), samples(h, sa, block));
        let (bx, by) = (samples(w, sb, block), samples(h, sb, block));
        for (y, row) in out.data.chunks_exact_mut(w * 4).enumerate() {
            for (x, dst) in row.chunks_exact_mut(4).enumerate() {
                let i = (ay[y] * w + ax[x]) * 4;
                let j = (by[y] * w + bx[x]) * 4;
                blend(dst, &a.data[i..i + 4], &b.data[j..j + 4], p, white);
            }
        }
        return;
    }
    let radius = width.hypot(height) * 0.5 * if kind == IrisClose { 1.0 - p } else { p };
    let n = h.min(8);
    // Test against the two bounding rays instead of evaluating atan2 per pixel.
    let (sin, cos) = (p * TAU).sin_cos();
    let shift = (0.06 * width * q).round() as usize;
    for (y, row) in out.data.chunks_exact_mut(w * 4).enumerate() {
        let (i, within) = band(y, h);
        let incoming = &b.data[y * w * 4..(y + 1) * w * 4];
        if kind == Glitch {
            let even = i % 2 == 0;
            let rank = i / 2 + if even { 0 } else { n.div_ceil(2) };
            if p * n as f64 >= rank as f64 + 0.5 {
                row.copy_from_slice(incoming);
            }
            if even {
                row.rotate_right(shift * 4);
            } else {
                row.rotate_left(shift * 4);
            }
            continue;
        }
        let dy = y as f64 + 0.5 - height / 2.0;
        let v = (y as f64 + 0.5) / height;
        for (x, dst) in row.chunks_exact_mut(4).enumerate() {
            let dx = x as f64 + 0.5 - width / 2.0;
            let u = (x as f64 + 0.5) / width;
            let reveal = match kind {
                IrisOpen => dx * dx + dy * dy <= radius * radius,
                IrisClose => dx * dx + dy * dy >= radius * radius,
                DiamondWipe => dx.abs() / width + dy.abs() / height <= p,
                ClockWipe => {
                    // Include pixels on the swept ray despite sin(pi) rounding.
                    let swept = dx * cos + dy * sin <= 1e-10;
                    if p <= 0.5 {
                        dx >= 0.0 && swept
                    } else {
                        dx >= 0.0 || swept
                    }
                }
                BarnDoorOpen => 2.0 * dx.abs() <= width * p,
                BarnDoorClose => 2.0 * dx.abs() >= width * (1.0 - p),
                DiagonalWipe => u + v <= 2.0 * p,
                BlindsHorizontal => within <= p,
                BlindsVertical => band(x, w).1 <= p,
                _ => unreachable!(),
            };
            if reveal {
                dst.copy_from_slice(&incoming[x * 4..x * 4 + 4]);
            }
        }
    }
}
