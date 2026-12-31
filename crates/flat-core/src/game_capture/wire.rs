#![forbid(unsafe_code)]
use super::*;
use GameCaptureFrameErrorV2 as E;
use GameColorSpace as Color;
use GamePixelFormatV2 as Format;

pub const GAME_CAPTURE_WIRE_VERSION_V2: u16 = 2;
pub const GAME_CAPTURE_FRAME_HEADER_BYTES_V2: usize = 96;
pub const GAME_CAPTURE_MAX_PAYLOAD_BYTES_V2: u64 = 265_420_800;
pub const GAME_CAPTURE_FLAG_DX12_HANDLE: u32 = 4;
pub const GAME_CAPTURE_FLAG_VULKAN_HANDLE: u32 = 8;

// Deserialize through String to reject externally tagged objects.
macro_rules! string_enum {
 ($name:ident, $repr:ident, $($variant:ident=$tag:literal=>$s:literal),+) => {
 #[derive(Clone,Copy,Debug,PartialEq,Eq,Serialize,Deserialize)]
 #[repr($repr)]
 #[serde(try_from="String")]
 pub enum $name { $(#[serde(rename=$s)] $variant=$tag),+ }
 impl TryFrom<String> for $name{
 type Error=&'static str;
 fn try_from(value:String)->Result<Self,Self::Error>{
 match value.as_str(){ $($s=>Ok(Self::$variant),)+ _=>Err("invalid capture value") }
 }}
 impl $name {fn tag(n:$repr)->Option<Self>{ match n {$($tag=>Some(Self::$variant),)+ _=>None} }}
 }
}
string_enum!(GameGraphicsApi,u16,Dx11=1=>"dx11",Dx12=2=>"dx12",Vulkan=3=>"vulkan");
string_enum!(GameColorSpace,u16,SdrSrgb=1=>"sdr_srgb",Hdr10Pq=2=>"hdr10_pq",HdrScRgbLinear=3=>"hdr_scrgb_linear");
string_enum!(GamePixelFormatV2,u32,Rgba8=1=>"rgba8",Bgra8=2=>"bgra8",Rgba16Float=3=>"rgba16_float",Rgb10a2Unorm=4=>"rgb10a2_unorm");
impl From<GamePixelFormat> for Format {
    fn from(value: GamePixelFormat) -> Self {
        match value {
            GamePixelFormat::Rgba8 => Self::Rgba8,
            GamePixelFormat::Bgra8 => Self::Bgra8,
        }
    }
}
impl Format {
    pub fn bytes_per_pixel(self) -> u32 {
        if self == Self::Rgba16Float {
            8
        } else {
            4
        }
    }
    pub fn color_space(self) -> Color {
        match self {
            Self::Rgba8 | Self::Bgra8 => Color::SdrSrgb,
            Self::Rgba16Float => Color::HdrScRgbLinear,
            Self::Rgb10a2Unorm => Color::Hdr10Pq,
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameCaptureFrameErrorV2 {
    HeaderLength,
    Magic,
    Version,
    HeaderSize,
    Reserved,
    PixelFormat,
    Dimensions,
    Sequence,
    Flags,
    GraphicsApi,
    ColorSpace,
    FormatColorPair,
    ApiFlagPair,
    Handle,
    DataOffset,
    Stride,
    PayloadLength,
    SdrWhite,
    HdrMetadata,
    FileLength,
    UnsupportedHandle,
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GameCaptureV2FrameInfo {
    pub frame_seq: u64,
    pub graphics_api: GameGraphicsApi,
    pub color_space: Color,
    pub sdr_white_nits: Option<f32>,
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GameCaptureFrameHeaderV2 {
    pub width: u32,
    pub height: u32,
    pub pixel_format: Format,
    pub flags: u32,
    pub frame_seq: u64,
    pub shared_handle: u64,
    pub data_offset: u32,
    pub stride_bytes: u32,
    pub payload_len: u64,
    pub graphics_api: GameGraphicsApi,
    pub color_space: Color,
    pub sdr_white_nits: f32,
    pub hdr_metadata_flags: u32,
    pub mastering_min_1e4_nits: u32,
    pub mastering_max_1e4_nits: u32,
    pub max_cll_nits: u32,
    pub max_fall_nits: u32,
    pub ready_fence_handle: u64,
}
impl GameCaptureFrameHeaderV2 {
    fn metadata_valid(&self) -> bool {
        let flags = self.hdr_metadata_flags;
        let (min, max, cll, fall) = (
            self.mastering_min_1e4_nits,
            self.mastering_max_1e4_nits,
            self.max_cll_nits,
            self.max_fall_nits,
        );
        let light = |bit: u32, n| {
            if flags & bit == 0 {
                n == 0
            } else {
                (1..=10000).contains(&n)
            }
        };
        (flags == 0 || self.color_space == Color::Hdr10Pq)
            && flags <= 7
            && (if flags & 1 == 0 {
                min == 0 && max == 0
            } else {
                min < max && max <= 100_000_000
            })
            && light(2, cll)
            && light(4, fall)
            && (cll == 0 || fall <= cll)
    }
    fn validate_body(&self) -> Result<u64, E> {
        if self.pixel_format.color_space() != self.color_space {
            return Err(E::FormatColorPair);
        }
        let cpu = self.flags == GAME_CAPTURE_FLAG_CPU_PAYLOAD;
        if !cpu
            && !matches!(
                (self.flags, self.graphics_api),
                (GAME_CAPTURE_FLAG_DX12_HANDLE, GameGraphicsApi::Dx12)
                    | (GAME_CAPTURE_FLAG_VULKAN_HANDLE, GameGraphicsApi::Vulkan)
            )
        {
            return Err(E::ApiFlagPair);
        }
        let (a, b) = (self.shared_handle, self.ready_fence_handle);
        if if cpu {
            a != 0 || b != 0
        } else {
            a == 0 || b == 0 || a == b
        } {
            return Err(E::Handle);
        }
        if self.data_offset != if cpu { 96 } else { 0 } {
            return Err(E::DataOffset);
        }
        let bpp = self.pixel_format.bytes_per_pixel();
        let tight = self.width.checked_mul(bpp).ok_or(E::Stride)?;
        let stride = self.stride_bytes;
        if if cpu {
            !(tight..=tight + 256).contains(&stride) || stride & (bpp - 1) != 0
        } else {
            stride != 0
        } {
            return Err(E::Stride);
        }
        if self.payload_len != u64::from(stride) * u64::from(self.height)
            || self.payload_len > GAME_CAPTURE_MAX_PAYLOAD_BYTES_V2
        {
            return Err(E::PayloadLength);
        }
        if if self.color_space == Color::SdrSrgb {
            self.sdr_white_nits.to_bits() != 0
        } else {
            !(80.0..=1000.0).contains(&self.sdr_white_nits)
        } {
            return Err(E::SdrWhite);
        }
        if !self.metadata_valid() {
            return Err(E::HdrMetadata);
        }
        Ok(96 + self.payload_len)
    }
}
fn check_prefix(width: u32, height: u32, seq: u64, flags: u32) -> Result<(), E> {
    if !crate::canvas_size_supported(width, height) {
        return Err(E::Dimensions);
    }
    if seq == 0 {
        return Err(E::Sequence);
    }
    if !matches!(
        flags,
        GAME_CAPTURE_FLAG_CPU_PAYLOAD
            | GAME_CAPTURE_FLAG_DX12_HANDLE
            | GAME_CAPTURE_FLAG_VULKAN_HANDLE
    ) {
        return Err(E::Flags);
    }
    Ok(())
}
pub fn decode_game_capture_frame_header_v2(
    bytes: &[u8],
    file_len: u64,
) -> Result<GameCaptureFrameHeaderV2, E> {
    let b: &[u8; 96] = bytes.try_into().map_err(|_| E::HeaderLength)?;
    let short = |i: usize| u16::from_le_bytes(b[i..i + 2].try_into().unwrap());
    let word = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
    let long = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
    if &b[..4] != b"FSGC" {
        return Err(E::Magic);
    }
    if short(4) != 2 {
        return Err(E::Version);
    }
    if short(6) != 96 {
        return Err(E::HeaderSize);
    }
    if word(84) != 0 {
        return Err(E::Reserved);
    }
    let pixel_format = Format::tag(word(16)).ok_or(E::PixelFormat)?;
    check_prefix(word(8), word(12), long(24), word(20))?;
    let h = GameCaptureFrameHeaderV2 {
        width: word(8),
        height: word(12),
        pixel_format,
        flags: word(20),
        frame_seq: long(24),
        shared_handle: long(32),
        data_offset: word(40),
        stride_bytes: word(44),
        payload_len: long(48),
        graphics_api: GameGraphicsApi::tag(short(56)).ok_or(E::GraphicsApi)?,
        color_space: Color::tag(short(58)).ok_or(E::ColorSpace)?,
        sdr_white_nits: f32::from_bits(word(60)),
        hdr_metadata_flags: word(64),
        mastering_min_1e4_nits: word(68),
        mastering_max_1e4_nits: word(72),
        max_cll_nits: word(76),
        max_fall_nits: word(80),
        ready_fence_handle: long(88),
    };
    if h.validate_body()? != file_len {
        return Err(E::FileLength);
    }
    Ok(h)
}
pub fn encode_game_capture_frame_header_v2(h: &GameCaptureFrameHeaderV2) -> Result<[u8; 96], E> {
    check_prefix(h.width, h.height, h.frame_seq, h.flags)?;
    h.validate_body()?;
    let mut b = [0; 96];
    b[..8].copy_from_slice(b"FSGC\x02\0\x60\0");
    b[8..12].copy_from_slice(&h.width.to_le_bytes());
    b[12..16].copy_from_slice(&h.height.to_le_bytes());
    b[16..20].copy_from_slice(&(h.pixel_format as u32).to_le_bytes());
    b[20..24].copy_from_slice(&h.flags.to_le_bytes());
    b[24..32].copy_from_slice(&h.frame_seq.to_le_bytes());
    b[32..40].copy_from_slice(&h.shared_handle.to_le_bytes());
    b[40..44].copy_from_slice(&h.data_offset.to_le_bytes());
    b[44..48].copy_from_slice(&h.stride_bytes.to_le_bytes());
    b[48..56].copy_from_slice(&h.payload_len.to_le_bytes());
    b[56..58].copy_from_slice(&(h.graphics_api as u16).to_le_bytes());
    b[58..60].copy_from_slice(&(h.color_space as u16).to_le_bytes());
    b[60..64].copy_from_slice(&h.sdr_white_nits.to_le_bytes());
    b[64..68].copy_from_slice(&h.hdr_metadata_flags.to_le_bytes());
    b[68..72].copy_from_slice(&h.mastering_min_1e4_nits.to_le_bytes());
    b[72..76].copy_from_slice(&h.mastering_max_1e4_nits.to_le_bytes());
    b[76..80].copy_from_slice(&h.max_cll_nits.to_le_bytes());
    b[80..84].copy_from_slice(&h.max_fall_nits.to_le_bytes());
    b[88..96].copy_from_slice(&h.ready_fence_handle.to_le_bytes());
    Ok(b)
}
