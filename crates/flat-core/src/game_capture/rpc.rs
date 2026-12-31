#![forbid(unsafe_code)]
use super::*;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GameSyntheticFrameV2 {
    pub width: u32,
    pub height: u32,
    pub pixel_format: GamePixelFormatV2,
    pub graphics_api: GameGraphicsApi,
    pub color_space: GameColorSpace,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sdr_white_nits: Option<f64>,
}
impl GameSyntheticFrameV2 {
    pub fn header(&self, frame_seq: u64) -> Result<GameCaptureFrameHeaderV2, GameCaptureRpcError> {
        let stride_bytes = self
            .width
            .checked_mul(self.pixel_format.bytes_per_pixel())
            .ok_or(Error::InvalidParams)?;
        let white = match (self.color_space, self.sdr_white_nits) {
            (GameColorSpace::SdrSrgb, None) => 0.,
            (GameColorSpace::SdrSrgb, Some(_)) => return Err(Error::InvalidParams),
            (_, None) => 203.,
            (_, Some(v)) if (80.0..=1000.0).contains(&v) => v as f32,
            _ => return Err(Error::InvalidParams),
        };
        let h = GameCaptureFrameHeaderV2 {
            width: self.width,
            height: self.height,
            pixel_format: self.pixel_format,
            flags: GAME_CAPTURE_FLAG_CPU_PAYLOAD,
            frame_seq,
            shared_handle: 0,
            data_offset: 96,
            stride_bytes,
            payload_len: u64::from(stride_bytes) * u64::from(self.height),
            graphics_api: self.graphics_api,
            color_space: self.color_space,
            sdr_white_nits: white,
            hdr_metadata_flags: 0,
            mastering_min_1e4_nits: 0,
            mastering_max_1e4_nits: 0,
            max_cll_nits: 0,
            max_fall_nits: 0,
            ready_fence_handle: 0,
        };
        encode_game_capture_frame_header_v2(&h).map_err(|_| Error::InvalidParams)?;
        Ok(h)
    }
}
#[derive(Debug, Clone, PartialEq)]
pub enum GameCaptureRpcCallV2 {
    Common(GameCaptureRpcCall),
    Publish(GameSyntheticFrameV2),
}
#[derive(Debug, Clone, PartialEq)]
pub struct GameCaptureRpcRequestV2 {
    pub id: u32,
    pub call: GameCaptureRpcCallV2,
}
const PUBLISH: &str = "PublishSyntheticFrameV2";
pub fn decode_game_capture_request_v2(
    line: &[u8],
    state: Option<(u32, Option<Phase>)>,
) -> Result<GameCaptureRpcRequestV2, Fault> {
    let (id, v) = envelope(line, state, PUBLISH)?;
    let fault = |error| Fault {
        id: Some(id),
        error,
    };
    let method = v["method"].as_str().ok_or(Error::InvalidRequest)?;
    let p = &v["params"];
    let call = match method {
        PUBLISH => {
            if !p.is_object() || p.get("sdrWhiteNits").is_some_and(Value::is_null) {
                return Err(fault(Error::InvalidParams));
            }
            let f: GameSyntheticFrameV2 =
                serde_json::from_value(p.clone()).map_err(|_| fault(Error::InvalidParams))?;
            f.header(1).map_err(fault)?;
            GameCaptureRpcCallV2::Publish(f)
        }
        "PublishSyntheticFrame" => return Err(fault(Error::MethodNotFound)),
        "AttachTarget" if p["target"] != "synthetic" => return Err(fault(Error::InvalidParams)),
        _ => GameCaptureRpcCallV2::Common(params(method, p).map_err(fault)?),
    };
    Ok(GameCaptureRpcRequestV2 { id, call })
}
pub fn encode_game_capture_request_v2(r: &GameCaptureRpcRequestV2) -> Result<Vec<u8>, Error> {
    let bytes = match &r.call {
        GameCaptureRpcCallV2::Common(call) => {
            encode_game_capture_request(&GameCaptureRpcRequest {
                id: r.id,
                call: call.clone(),
            })?
        }
        GameCaptureRpcCallV2::Publish(frame) => {
            frame.header(1)?;
            record(json!({"jsonrpc":"2.0","id":r.id,"method":PUBLISH,"params":frame}))
        }
    };
    decode_game_capture_request_v2(&bytes, None).map_err(|f| f.error)?;
    Ok(bytes)
}
pub fn encode_game_capture_reply_v2(r: &GameCaptureRpcReply) -> Result<Vec<u8>, Error> {
    encode_reply(r, true)
}
pub fn decode_game_capture_reply_v2(
    line: &[u8],
    request: &GameCaptureRpcRequestV2,
) -> Result<GameCaptureRpcReply, Fault> {
    let call = match &request.call {
        GameCaptureRpcCallV2::Common(
            Call::PublishSyntheticFrame { .. }
            | Call::AttachTarget {
                target: Target::Window { .. },
            },
        ) => return Err(Error::InvalidRequest.into()),
        GameCaptureRpcCallV2::Common(c) => Some(c),
        GameCaptureRpcCallV2::Publish(_) => None,
    };
    decode_reply(line, request.id, call, true)
}
