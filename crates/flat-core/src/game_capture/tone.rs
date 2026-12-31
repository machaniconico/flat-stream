#![forbid(unsafe_code)]
use super::{GameColorSpace as Color, GamePixelFormatV2 as Format};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameToneMapError {
    Input,
    SdrWhite,
}

fn half(bytes: &[u8]) -> f64 {
    let bits = u16::from_le_bytes([bytes[0], bytes[1]]);
    let fraction = f64::from(bits & 1023);
    let magnitude = match (bits >> 10) & 31 {
        0 => fraction * 2f64.powi(-24),
        31 if fraction == 0. => f64::INFINITY,
        31 => f64::NAN,
        exp => (1. + fraction / 1024.) * 2f64.powi(i32::from(exp) - 15),
    };
    if bits & 0x8000 != 0 {
        -magnitude
    } else {
        magnitude
    }
}
fn sanitize(v: f64, max: f64) -> f64 {
    if v > 0. {
        v.min(max)
    } else {
        0.
    }
}
fn pq(code: u32) -> f64 {
    let p = (f64::from(code) / 1023.).powf(32. / 2523.);
    sanitize(
        10000.
            * ((p - 3424. / 4096.).max(0.) / (2413. / 128. - 2392. / 128. * p))
                .powf(16384. / 2610.),
        10000.,
    )
}
fn byte(v: f64) -> u8 {
    (sanitize(v, 1.) * 255. + 0.5).floor() as u8
}
pub fn tone_map_game_hdr_pixel(
    pixel_format: Format,
    color_space: Color,
    source: &[u8],
    sdr_white_nits: f32,
) -> Result<[u8; 4], GameToneMapError> {
    if pixel_format.color_space() != color_space
        || color_space == Color::SdrSrgb
        || source.len() != pixel_format.bytes_per_pixel() as usize
    {
        return Err(GameToneMapError::Input);
    }
    if !(80.0..=1000.0).contains(&sdr_white_nits) {
        return Err(GameToneMapError::SdrWhite);
    }
    let (rgb, alpha) = if color_space == Color::Hdr10Pq {
        let word = u32::from_le_bytes(source.try_into().unwrap());
        let [r, g, b] = [word & 1023, (word >> 10) & 1023, (word >> 20) & 1023].map(pq);
        (
            [
                1.660491 * r - 0.587641 * g - 0.072850 * b,
                -0.124550 * r + 1.132900 * g - 0.008350 * b,
                -0.018151 * r - 0.100579 * g + 1.118730 * b,
            ],
            (word >> 30) as u8 * 85,
        )
    } else {
        (
            [0, 2, 4].map(|i| half(&source[i..]) * 80.),
            byte(half(&source[6..])),
        )
    };
    let rgb = rgb.map(|v| sanitize(v, 10000.) / f64::from(sdr_white_nits));
    let peak = rgb.into_iter().fold(0., f64::max);
    if peak == 0. {
        return Ok([0, 0, 0, alpha]);
    }
    let mapped = if peak <= 1. {
        0.75 * peak
    } else {
        1. - 0.25 / (1. + (peak - 1.) / 4.)
    };
    let [r, g, b] = rgb.map(|v| {
        let u = v / peak * mapped;
        byte(if u <= 0.0031308 {
            12.92 * u
        } else {
            1.055 * u.powf(1. / 2.4) - 0.055
        })
    });
    Ok([r, g, b, alpha])
}
