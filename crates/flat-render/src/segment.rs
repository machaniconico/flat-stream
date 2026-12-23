//! Full-layer segmentation at bounded resolution. Only the final sampling runs on tiles.
use crate::{renderer::LayerRegion, Frame};
use flat_core::{parse_color, BackgroundMode, LayerFilter, LayerFilterKind};
use std::{
    collections::VecDeque,
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{Arc, Mutex},
};

pub const SEGMENT_MAX_SIDE: u32 = 256;
pub const MAX_MATTE_STATES: usize = 64;
pub const FEATHER_MAX_RADIUS: u32 = 8;
pub const BACKGROUND_BLUR_MAX_RADIUS: u32 = 64;

pub struct SegmentInput<'a> {
    pub width: u32,
    pub height: u32,
    pub rgba: &'a [u8],
}
#[derive(Debug)]
pub enum SegmentError {
    Unavailable(String),
    Failed(String),
}
/// Produces one byte per proxy pixel (0 background, 255 foreground).
/// Backends run under the matte cache lock and must not re-enter the renderer.
pub trait Segmenter: Send + Sync {
    fn name(&self) -> &str;
    fn is_model(&self) -> bool {
        false
    }
    fn segment(&self, input: SegmentInput<'_>, matte: &mut [u8]) -> Result<(), SegmentError>;
}
pub struct HeuristicSegmenter;
impl Segmenter for HeuristicSegmenter {
    fn name(&self) -> &str {
        "builtin-heuristic"
    }
    fn segment(&self, input: SegmentInput<'_>, matte: &mut [u8]) -> Result<(), SegmentError> {
        heuristic_matte(input, matte);
        Ok(())
    }
}
#[derive(Default, Debug, Copy, Clone)]
pub struct SegmentStats {
    pub segment_calls: u64,
    pub failures: u64,
    pub states: usize,
}
pub fn proxy_size(w: u32, h: u32) -> (u32, u32) {
    let m = w.max(h) as u64;
    if w.min(h) == 0 {
        return (0, 0);
    }
    if m <= SEGMENT_MAX_SIDE as u64 {
        return (w, h);
    }
    let side = |n: u32| ((n as u64 * SEGMENT_MAX_SIDE as u64 + m / 2) / m).max(1) as u32;
    (side(w), side(h))
}

pub fn heuristic_matte(input: SegmentInput<'_>, matte: &mut [u8]) {
    let SegmentInput {
        width: w,
        height: h,
        rgba,
    } = input;
    if w.min(h) == 0
        || w.max(h) > SEGMENT_MAX_SIDE
        || matte.len() != (w * h) as usize
        || rgba.len() != matte.len() * 4
    {
        matte.fill(0);
        return;
    }
    let b = (w.min(h) / 16).max(1);
    let end = b.max(2 * h / 3);
    let mut refs = Vec::new();
    for (xs, ys) in [(0..w, 0..b), (0..b, b..end), (w - b..w, b..end)] {
        let mut sum = [0u32; 3];
        let mut n = 0;
        for y in ys {
            for x in xs.clone() {
                let i = ((y * w + x) * 4) as usize;
                if rgba[i + 3] >= 128 {
                    n += 1;
                    for c in 0..3 {
                        sum[c] += rgba[i + c] as u32
                    }
                }
            }
        }
        if n > 0 {
            refs.push(sum.map(|s| (s / n) as u8))
        }
    }
    if refs.is_empty() {
        matte.fill(255);
        return;
    }
    let raw: Vec<_> = rgba
        .chunks_exact(4)
        .map(|p| {
            let d = refs
                .iter()
                .map(|r| (0..3).map(|c| p[c].abs_diff(r[c]) as u32).sum::<u32>())
                .min()
                .unwrap_or(144);
            (d.saturating_sub(48).min(96) * 255 / 96) as u8
        })
        .collect();
    for y in 0..h {
        for x in 0..w {
            let mut values: [u8; 9] = std::array::from_fn(|i| {
                let xx = (x + i as u32 % 3).saturating_sub(1).min(w - 1);
                let yy = (y + i as u32 / 3).saturating_sub(1).min(h - 1);
                raw[(yy * w + xx) as usize]
            });
            values.sort_unstable();
            matte[(y * w + x) as usize] = values[4];
        }
    }
}
pub fn smoothing_q(s: f32) -> u32 {
    (s.clamp(0., 0.95) * 256.).round() as u32
}
fn rounded(s: u16) -> u8 {
    ((s as u32 + 128) >> 8).min(255) as u8
}
pub fn ema_step(state: &mut [u16], raw: &[u8], q: u32) -> Vec<u8> {
    let q = q.min(256);
    state
        .iter_mut()
        .zip(raw)
        .map(|(s, &v)| {
            *s = (((*s as u32) * q + ((v as u32) << 8) * (256 - q) + 128) >> 8) as u16;
            rounded(*s)
        })
        .collect()
}
pub fn feather_radius(f: f32, w: u32, h: u32) -> u32 {
    ((f * w.min(h) as f32 / 16.).round() as u32).min(FEATHER_MAX_RADIUS)
}

// Separable minimum or sliding box average with replicated edges.
fn spatial(data: &[u8], w: usize, h: usize, r: usize, minimum: bool) -> Vec<u8> {
    let mut src = data.to_vec();
    let mut dst = vec![0; data.len()];
    let n = (2 * r + 1) as u32;
    for (lines, len, step, pitch) in [(h, w, 1, w), (w, h, w, 1)] {
        for line in 0..lines {
            let at = |i: usize| src[line * pitch + i.saturating_sub(r).min(len - 1) * step];
            let mut sum: u32 = (0..=2 * r).map(|i| at(i) as u32).sum();
            for x in 0..len {
                dst[line * pitch + x * step] = if minimum {
                    (x..=x + 2 * r).map(at).min().unwrap_or(0)
                } else {
                    ((sum + n / 2) / n) as u8
                };
                sum = sum - at(x) as u32 + at(x + 2 * r + 1) as u32;
            }
        }
        std::mem::swap(&mut src, &mut dst);
    }
    src
}
pub fn feather_matte(m: &[u8], w: u32, h: u32, r: u32) -> Vec<u8> {
    if r == 0 || w.min(h) == 0 || w.max(h) > SEGMENT_MAX_SIDE || m.len() != (w * h) as usize {
        return m.to_vec();
    }
    let (w, h, r) = (w as usize, h as usize, r.min(FEATHER_MAX_RADIUS) as usize);
    spatial(&spatial(m, w, h, r, true), w, h, r, false)
}

type Key = (String, String, u32, u32);
struct Entry {
    key: Key,
    tick: u64,
    hash: u64,
    raw: Vec<u8>,
    state: Vec<u16>,
}
#[derive(Default)]
struct Cache {
    entries: VecDeque<Entry>,
    stats: SegmentStats,
}
pub(crate) struct Pipeline {
    backend: Arc<dyn Segmenter>,
    cache: Mutex<Cache>,
}
impl Default for Pipeline {
    fn default() -> Self {
        Self::new(Arc::new(HeuristicSegmenter))
    }
}
impl std::fmt::Debug for Pipeline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pipeline")
            .field("stats", &self.stats())
            .finish()
    }
}
pub(crate) fn active(f: &LayerFilter) -> bool {
    f.enabled && matches!(f.kind,LayerFilterKind::BackgroundRemoval{strength,..} if strength>0.)
}
impl Pipeline {
    pub fn new(backend: Arc<dyn Segmenter>) -> Self {
        Self {
            backend,
            cache: Mutex::default(),
        }
    }
    pub fn stats(&self) -> SegmentStats {
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).stats
    }
    fn smoothed(&self, key: Key, tick: u64, image: &Frame, q: u32) -> Vec<u8> {
        let hash = image.data.iter().fold(0xcbf29ce484222325u64, |a, &b| {
            (a ^ b as u64).wrapping_mul(0x100000001b3)
        });
        // Keep the cache ordered by access, independently of the frame clock.
        // Segment into a separate buffer so a partial write cannot escape on failure.
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let old = cache
            .entries
            .iter()
            .position(|e| e.key == key)
            .and_then(|i| cache.entries.remove(i));
        let first = old.is_none();
        let mut e = old.unwrap_or_else(|| Entry {
            key,
            tick,
            hash,
            raw: vec![0; image.data.len() / 4],
            state: vec![0; image.data.len() / 4],
        });
        let changed = first || e.hash != hash;
        if changed {
            cache.stats.segment_calls += 1;
            let input = SegmentInput {
                width: image.width,
                height: image.height,
                rgba: &image.data,
            };
            let mut raw = vec![0; e.raw.len()];
            if matches!(
                catch_unwind(AssertUnwindSafe(|| self.backend.segment(input, &mut raw))),
                Ok(Ok(()))
            ) {
                e.raw = raw
            } else {
                cache.stats.failures += 1
            }
        }
        let out = if changed || tick != e.tick {
            ema_step(&mut e.state, &e.raw, if first { 0 } else { q })
        } else {
            e.state.iter().copied().map(rounded).collect()
        };
        e.hash = hash;
        e.tick = tick;
        if cache.entries.len() == MAX_MATTE_STATES {
            cache.entries.pop_front();
        }
        cache.entries.push_back(e);
        cache.stats.states = cache.entries.len();
        out
    }
    pub fn run(
        &self,
        layer: &str,
        tick: u64,
        mut image: Frame,
        filters: &[LayerFilter],
    ) -> Vec<Matte> {
        let (w, h) = (image.width, image.height);
        let region = LayerRegion {
            full_w: w,
            full_h: h,
            x0: 0,
            y0: 0,
        };
        let mut result = Vec::new();
        for f in filters.iter().filter(|f| f.enabled) {
            if let LayerFilterKind::BackgroundRemoval {
                mode,
                strength,
                background_color,
                edge_feather,
                temporal_smoothing,
                background_blur,
            } = &f.kind
            {
                if !active(f) {
                    continue;
                }
                let mask = self.smoothed(
                    (layer.into(), f.id.clone(), w, h),
                    tick,
                    &image,
                    smoothing_q(*temporal_smoothing),
                );
                let alpha = feather_matte(&mask, w, h, feather_radius(*edge_feather, w, h));
                let bg = match mode {
                    BackgroundMode::Transparent => None,
                    BackgroundMode::Color => Some(
                        parse_color(background_color)[..3]
                            .iter()
                            .map(|&v| vec![v])
                            .collect(),
                    ),
                    BackgroundMode::Blur => {
                        let r = ((*background_blur * w.min(h) as f32 / 8.).round() as u32)
                            .clamp(1, BACKGROUND_BLUR_MAX_RADIUS)
                            as usize;
                        let blur = |v: &[u8]| spatial(v, w as usize, h as usize, r, false);
                        Some(
                            (0..3)
                                .map(|c| {
                                    let v: Vec<_> =
                                        image.data.chunks_exact(4).map(|p| p[c]).collect();
                                    blur(&blur(&v))
                                })
                                .collect(),
                        )
                    }
                };
                let matte = Matte {
                    w,
                    h,
                    alpha,
                    bg,
                    strength: *strength,
                };
                matte.apply(&mut image, region);
                result.push(matte)
            } else {
                crate::filters::apply_region(&mut image, std::slice::from_ref(f), region)
            }
        }
        result
    }
}
pub(crate) struct Matte {
    w: u32,
    h: u32,
    alpha: Vec<u8>,
    bg: Option<Vec<Vec<u8>>>,
    strength: f32,
}
impl Matte {
    pub fn apply(&self, image: &mut Frame, region: LayerRegion) {
        let axis = |x: u32, p: u32, full: u32| {
            let u = if p == full {
                x as f64
            } else {
                ((x as f64 + 0.5) * p as f64 / full as f64 - 0.5).clamp(0., (p - 1) as f64)
            };
            (u as u32, (u as u32 + 1).min(p - 1), u.fract())
        };
        for (i, pixel) in image.data.chunks_exact_mut(4).enumerate() {
            let (x, x1, fx) = axis(
                (region.x0 + i as u32 % image.width) % region.full_w,
                self.w,
                region.full_w,
            );
            let (y, y1, fy) = axis(
                (region.y0 + i as u32 / image.width) % region.full_h,
                self.h,
                region.full_h,
            );
            let sample = |v: &[u8]| {
                if v.len() == 1 {
                    return v[0] as f64;
                }
                let row = |j| {
                    v[(j * self.w + x) as usize] as f64 * (1. - fx)
                        + v[(j * self.w + x1) as usize] as f64 * fx
                };
                row(y) * (1. - fy) + row(y1) * fy
            };
            let k = 1. - self.strength as f64 * (1. - sample(&self.alpha) / 255.);
            if let Some(bg) = &self.bg {
                for (c, b) in pixel.iter_mut().zip(bg) {
                    *c = (*c as f64 * k + sample(b) * (1. - k)).round() as u8
                }
            } else {
                pixel[3] = (pixel[3] as f64 * k).round() as u8
            }
        }
    }
}
