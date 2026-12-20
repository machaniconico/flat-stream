//! Little-endian FSCM v1. Header: magic[4], version u16, format u16,
//! width/height/fps u32, sequence u64, payload bytes u32. No padding.
use crate::OutputError;
use flat_render::Frame;

pub const HEADER_LEN: usize = 32;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum PixelFormat {
    Rgba = 1,
    Bgra = 2,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Packet<'a> {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub sequence: u64,
    pub format: PixelFormat,
    pub payload: &'a [u8],
}

fn invalid() -> OutputError {
    OutputError::InvalidConfig("invalid virtual camera frame packet".into())
}

pub(super) fn payload_len(w: u32, h: u32, fps: u32) -> Result<u32, OutputError> {
    w.checked_mul(h)
        .and_then(|n| n.checked_mul(4))
        .filter(|_| flat_core::canvas_size_supported(w, h) && (1..=240).contains(&fps))
        .ok_or_else(invalid)
}

pub fn encode(
    frame: &Frame,
    fps: u32,
    sequence: u64,
    format: PixelFormat,
) -> Result<Vec<u8>, OutputError> {
    let len = payload_len(frame.width, frame.height, fps)?;
    if frame.data.len() != len as usize {
        return Err(invalid());
    }
    let mut bytes = Vec::with_capacity(HEADER_LEN + len as usize);
    bytes.extend_from_slice(b"FSCM\x01\x00");
    bytes.extend((format as u16).to_le_bytes());
    for v in [frame.width, frame.height, fps] {
        bytes.extend(v.to_le_bytes());
    }
    bytes.extend(sequence.to_le_bytes());
    bytes.extend(len.to_le_bytes());
    bytes.extend_from_slice(&frame.data);
    if format == PixelFormat::Bgra {
        for pixel in bytes[HEADER_LEN..].chunks_exact_mut(4) {
            pixel.swap(0, 2);
        }
    }
    Ok(bytes)
}

pub fn decode(bytes: &[u8]) -> Result<Packet<'_>, OutputError> {
    let (header, payload) = bytes.split_at_checked(HEADER_LEN).ok_or_else(invalid)?;
    if &header[..6] != b"FSCM\x01\x00" {
        return Err(invalid());
    }
    let format = match &header[6..8] {
        [1, 0] => PixelFormat::Rgba,
        [2, 0] => PixelFormat::Bgra,
        _ => return Err(invalid()),
    };
    let field = |i: usize| u32::from_le_bytes(header[i..i + 4].try_into().unwrap());
    let (width, height, fps) = (field(8), field(12), field(16));
    let sequence = u64::from_le_bytes(header[20..28].try_into().unwrap());
    if field(28) != payload_len(width, height, fps)? || payload.len() != field(28) as usize {
        return Err(invalid());
    }
    Ok(Packet {
        width,
        height,
        fps,
        sequence,
        format,
        payload,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roundtrip_and_bounds() {
        let mut frame = Frame::filled(2, 1, [1, 2, 3, 4]);
        for (format, pixel) in [
            (PixelFormat::Rgba, [1, 2, 3, 4]),
            (PixelFormat::Bgra, [3, 2, 1, 4]),
        ] {
            let mut bytes = encode(&frame, 60, u64::MAX, format).unwrap();
            assert_eq!(
                decode(&bytes).unwrap(),
                Packet {
                    width: 2,
                    height: 1,
                    fps: 60,
                    sequence: u64::MAX,
                    format,
                    payload: &pixel.repeat(2)
                }
            );
            for i in 0..bytes.len() {
                assert!(decode(&bytes[..i]).is_err());
            }
            for i in [0, 4, 6, 8, 12, 16, 28] {
                let mut bad = bytes.clone();
                bad[i..i + 4].fill(255);
                assert!(decode(&bad).is_err());
            }
            bytes.push(0);
            assert!(decode(&bytes).is_err());
        }
        for fps in [0, 241] {
            assert!(encode(&frame, fps, 0, PixelFormat::Rgba).is_err());
        }
        frame.data.pop();
        assert!(encode(&frame, 30, 0, PixelFormat::Rgba).is_err());
        frame.width = u32::MAX;
        frame.height = u32::MAX;
        assert!(encode(&frame, 30, 0, PixelFormat::Rgba).is_err());
    }
}
