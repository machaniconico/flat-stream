#![forbid(unsafe_code)]
use super::*;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case", try_from = "String")]
pub enum VulkanLayerStatus {
    Unsupported,
    Missing,
    Invalid,
    Disabled,
    Ready,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case", try_from = "String")]
pub enum GameToneMap {
    None,
    HdrToSdr,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct GameCaptureFrameDetailsV2 {
    pub graphics_api: GameGraphicsApi,
    pub color_space: GameColorSpace,
    pub tone_map: GameToneMap,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub sdr_white_nits: Option<f64>,
}
impl GameCaptureFrameDetailsV2 {
    fn valid(&self) -> bool {
        match self.color_space {
            GameColorSpace::SdrSrgb => {
                self.tone_map == GameToneMap::None && self.sdr_white_nits.is_none()
            }
            _ => {
                self.tone_map == GameToneMap::HdrToSdr
                    && self
                        .sdr_white_nits
                        .is_some_and(|n| (80.0..=1000.0).contains(&n))
            }
        }
    }
    pub fn from_info(info: GameCaptureV2FrameInfo) -> Option<Self> {
        let f = Self {
            graphics_api: info.graphics_api,
            color_space: info.color_space,
            tone_map: if info.color_space == GameColorSpace::SdrSrgb {
                GameToneMap::None
            } else {
                GameToneMap::HdrToSdr
            },
            sdr_white_nits: info.sdr_white_nits.map(f64::from),
        };
        (info.frame_seq > 0 && f.valid()).then_some(f)
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(remote = "Self", rename_all = "camelCase", deny_unknown_fields)]
pub struct GameCaptureDetailsV2 {
    pub schema_version: u8,
    pub supported_graphics_apis: Vec<GameGraphicsApi>,
    pub vulkan_layer: VulkanLayerStatus,
    pub status: GameCaptureStatus,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub frame: Option<GameCaptureFrameDetailsV2>,
}
pub const GAME_GRAPHICS_APIS: [GameGraphicsApi; 3] = [
    GameGraphicsApi::Dx11,
    GameGraphicsApi::Dx12,
    GameGraphicsApi::Vulkan,
];
impl Serialize for GameCaptureDetailsV2 {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        Self::serialize(self, s)
    }
}
impl<'de> Deserialize<'de> for GameCaptureDetailsV2 {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = Self::deserialize(d)?;
        if v.schema_version != 2
            || (!v.supported_graphics_apis.is_empty()
                && v.supported_graphics_apis != GAME_GRAPHICS_APIS)
            || v.frame.is_some_and(|f| {
                !f.valid()
                    || v.status.state != GameCaptureState::HookActive
                    || v.supported_graphics_apis.is_empty()
            })
        {
            return Err(serde::de::Error::custom("invalid capture details"));
        }
        Ok(v)
    }
}

impl TryFrom<String> for VulkanLayerStatus {
    type Error = &'static str;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        match s.as_str() {
            "unsupported" => Ok(Self::Unsupported),
            "missing" => Ok(Self::Missing),
            "invalid" => Ok(Self::Invalid),
            "disabled" => Ok(Self::Disabled),
            "ready" => Ok(Self::Ready),
            _ => Err("invalid layer status"),
        }
    }
}
impl TryFrom<String> for GameToneMap {
    type Error = &'static str;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        match s.as_str() {
            "none" => Ok(Self::None),
            "hdr_to_sdr" => Ok(Self::HdrToSdr),
            _ => Err("invalid tone map"),
        }
    }
}
