use crate::Frame;

pub fn browser_premultiplied_to_frame(width: u32, height: u32, mut rgba: Vec<u8>) -> Option<Frame> {
    if !(1..=3840).contains(&width)
        || !(1..=3840).contains(&height)
        || rgba.len() != (width * height * 4) as usize
    {
        return None;
    }
    for pixel in rgba.chunks_exact_mut(4) {
        let alpha = u32::from(pixel[3]);
        for c in &mut pixel[..3] {
            let value = u32::from(*c);
            if value > alpha {
                return None;
            }
            *c = (value * 255 + alpha / 2).checked_div(alpha).unwrap_or(0) as u8;
        }
    }
    Frame::from_rgba(width, height, rgba).ok()
}

pub fn blend_browser_transition(from: &Frame, to: &Frame, progress: f32) -> Option<Frame> {
    if !progress.is_finite()
        || !from.is_valid()
        || !to.is_valid()
        || from.width != to.width
        || from.height != to.height
    {
        return None;
    }
    if progress <= 0.0 {
        return Some(from.clone());
    }
    if progress >= 1.0 {
        return Some(to.clone());
    }
    let t = f64::from(progress);
    let mut out = from.clone();
    for (a, b) in out.data.chunks_exact_mut(4).zip(to.data.chunks_exact(4)) {
        let left = f64::from(a[3]) * (1.0 - t);
        let right = f64::from(b[3]) * t;
        let alpha = left + right;
        a[3] = alpha.round() as u8;
        for i in 0..3 {
            a[i] = if a[3] == 0 {
                0
            } else {
                ((f64::from(a[i]) * left + f64::from(b[i]) * right) / alpha).round() as u8
            };
        }
    }
    Some(out)
}
