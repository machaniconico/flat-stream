#![forbid(unsafe_code)]

//! Phase 5A-2 acceptance at the public codec, process, and file-ring boundaries.

use flat_capture::texture_share::{
    GameCaptureReceiver, GameCaptureSessionDir, TextureReceiver, TextureShareError,
};
use flat_capture::NativePixelFormat;
use flat_core::game_capture::{
    decode_game_capture_frame_header, decode_game_capture_frame_header_v2,
    encode_game_capture_frame_header_v2, generate_vulkan_layer_manifest, tone_map_game_hdr_pixel,
    validate_vulkan_layer_manifest, GameCaptureFrameError, GameCaptureFrameErrorV2 as WireError,
    GameCaptureFrameHeaderV2, GameColorSpace as Color, GameGraphicsApi as Api,
    GamePixelFormatV2 as Format, GameToneMapError, VulkanLayerManifestError as ManifestError,
    GAME_CAPTURE_FLAG_DX12_HANDLE, GAME_CAPTURE_FLAG_VULKAN_HANDLE,
    GAME_CAPTURE_FRAME_HEADER_BYTES, GAME_CAPTURE_FRAME_HEADER_BYTES_V2,
    GAME_CAPTURE_MAX_PAYLOAD_BYTES, GAME_CAPTURE_MAX_PAYLOAD_BYTES_V2, GAME_CAPTURE_WIRE_VERSION,
    GAME_CAPTURE_WIRE_VERSION_V2,
};
use serde_json::{json, Value};
use std::{
    fs::{self, OpenOptions},
    io::{self, BufRead, BufReader, Write},
    path::PathBuf,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant},
};

const WAIT: Duration = Duration::from_secs(5);
const SHARED: u64 = 0xf123_4567_89ab_cdef;
const FENCE: u64 = 0xe123_4567_89ab_cdef;
const PQ: [u16; 6] = [0, 497, 594, 769, 923, 1023];
const HALF: [u16; 6] = [0, 0x3c00, 0x4113, 0x4a40, 0x5240, 0x57d0];
const DEFAULT_GRAY: [u8; 6] = [0, 148, 225, 240, 250, 253];

fn le<const N: usize>(bytes: &mut [u8], offset: usize, value: [u8; N]) {
    bytes[offset..offset + N].copy_from_slice(&value);
}

fn cpu(
    width: u32,
    height: u32,
    format: u32,
    api: u16,
    color: u16,
    stride: u32,
    seq: u64,
) -> [u8; 96] {
    let mut bytes = [0; 96];
    bytes[..8].copy_from_slice(b"FSGC\x02\0\x60\0");
    le(&mut bytes, 8, width.to_le_bytes());
    le(&mut bytes, 12, height.to_le_bytes());
    le(&mut bytes, 16, format.to_le_bytes());
    le(&mut bytes, 20, 1u32.to_le_bytes());
    le(&mut bytes, 24, seq.to_le_bytes());
    le(&mut bytes, 40, 96u32.to_le_bytes());
    le(&mut bytes, 44, stride.to_le_bytes());
    le(
        &mut bytes,
        48,
        (u64::from(stride) * u64::from(height)).to_le_bytes(),
    );
    le(&mut bytes, 56, api.to_le_bytes());
    le(&mut bytes, 58, color.to_le_bytes());
    if color != 1 {
        le(&mut bytes, 60, 203f32.to_le_bytes());
    }
    bytes
}

fn descriptor(flag: u32, api: u16, format: u32, color: u16) -> [u8; 96] {
    let mut bytes = cpu(2, 1, format, api, color, 0, 1);
    le(&mut bytes, 20, flag.to_le_bytes());
    le(&mut bytes, 32, SHARED.to_le_bytes());
    le(&mut bytes, 40, 0u32.to_le_bytes());
    le(&mut bytes, 88, FENCE.to_le_bytes());
    bytes
}

fn v1_bgra() -> [u8; 56] {
    let mut bytes = [0; 56];
    bytes[..8].copy_from_slice(b"FSGC\x01\0\0\0");
    for (offset, word) in [(8, 2u32), (12, 2), (16, 2), (20, 1), (40, 56), (44, 8)] {
        le(&mut bytes, offset, word.to_le_bytes());
    }
    le(&mut bytes, 24, 1u64.to_le_bytes());
    le(&mut bytes, 48, 16u64.to_le_bytes());
    bytes
}

fn round_trip(bytes: [u8; 96], len: u64) -> GameCaptureFrameHeaderV2 {
    let decoded = decode_game_capture_frame_header_v2(&bytes, len).unwrap();
    assert_eq!(
        encode_game_capture_frame_header_v2(&decoded).unwrap(),
        bytes
    );
    decoded
}

fn wire_error(bytes: &[u8], len: u64, expected: WireError) {
    assert_eq!(
        decode_game_capture_frame_header_v2(bytes, len).unwrap_err(),
        expected
    );
}

#[test]
fn wire_v2_cpu_layout_and_wire_v1_rejection_are_exact() {
    let bytes = cpu(2, 1, 3, 2, 3, 16, 0x0102_0304_0506_0708);
    let expected = GameCaptureFrameHeaderV2 {
        width: 2,
        height: 1,
        pixel_format: Format::Rgba16Float,
        flags: 1,
        frame_seq: 0x0102_0304_0506_0708,
        shared_handle: 0,
        data_offset: 96,
        stride_bytes: 16,
        payload_len: 16,
        graphics_api: Api::Dx12,
        color_space: Color::HdrScRgbLinear,
        sdr_white_nits: 203.0,
        hdr_metadata_flags: 0,
        mastering_min_1e4_nits: 0,
        mastering_max_1e4_nits: 0,
        max_cll_nits: 0,
        max_fall_nits: 0,
        ready_fence_handle: 0,
    };
    assert_eq!(
        encode_game_capture_frame_header_v2(&expected).unwrap(),
        bytes
    );
    assert_eq!(
        decode_game_capture_frame_header_v2(&bytes, 112).unwrap(),
        expected
    );
    assert_eq!(GAME_CAPTURE_FRAME_HEADER_BYTES_V2, 96);
    assert_eq!(GAME_CAPTURE_WIRE_VERSION_V2, 2);
    assert_eq!(GAME_CAPTURE_MAX_PAYLOAD_BYTES_V2, 265_420_800);
    assert_eq!(GAME_CAPTURE_FRAME_HEADER_BYTES, 56);
    assert_eq!(GAME_CAPTURE_WIRE_VERSION, 1);
    assert_eq!(GAME_CAPTURE_MAX_PAYLOAD_BYTES, 132_710_400);
    assert!(matches!(
        decode_game_capture_frame_header(&bytes[..56], 112),
        Err(GameCaptureFrameError::Version)
    ));
    let mut old = v1_bgra();
    assert!(decode_game_capture_frame_header(&old, 72).is_ok());
    wire_error(&old, 72, WireError::HeaderLength);
    le(&mut old, 20, 4u32.to_le_bytes());
    assert!(matches!(
        decode_game_capture_frame_header(&old, 72),
        Err(GameCaptureFrameError::Flags)
    ));
}

#[test]
fn wire_v2_native_handles_are_exclusive_and_lossless() {
    assert_eq!(GAME_CAPTURE_FLAG_DX12_HANDLE, 4);
    assert_eq!(GAME_CAPTURE_FLAG_VULKAN_HANDLE, 8);
    let root = Temp::new();
    for (flag, api, format, color, expected_api) in
        [(4, 2, 4, 2, Api::Dx12), (8, 3, 3, 3, Api::Vulkan)]
    {
        let valid = descriptor(flag, api, format, color);
        let decoded = round_trip(valid, 96);
        assert_eq!(decoded.graphics_api, expected_api);
        assert_eq!(
            (decoded.shared_handle, decoded.ready_fence_handle),
            (SHARED, FENCE)
        );
        wire_error(&valid, 95, WireError::FileLength);
        wire_error(&valid, 97, WireError::FileLength);
        for flags in [0u32, 2, 3, 5, 12] {
            let mut bytes = valid;
            le(&mut bytes, 20, flags.to_le_bytes());
            wire_error(&bytes, 96, WireError::Flags);
        }
        let mut bad_type = decoded;
        bad_type.flags = if flag == 4 { 8 } else { 4 };
        assert_eq!(
            encode_game_capture_frame_header_v2(&bad_type).unwrap_err(),
            WireError::ApiFlagPair
        );
        let mut bytes = valid;
        le(
            &mut bytes,
            56,
            (if api == 2 { 3u16 } else { 2 }).to_le_bytes(),
        );
        wire_error(&bytes, 96, WireError::ApiFlagPair);
        for (offset, value) in [(32, 0), (88, 0), (88, SHARED)] {
            let mut bytes = valid;
            le(&mut bytes, offset, value.to_le_bytes());
            wire_error(&bytes, 96, WireError::Handle);
        }
        for (offset, error) in [
            (40, WireError::DataOffset),
            (44, WireError::Stride),
            (48, WireError::PayloadLength),
        ] {
            let mut bytes = valid;
            bytes[offset] = 1;
            wire_error(&bytes, 96, error);
        }
        let session = root.session();
        write_slot(&session, 0, &valid, &[]);
        let mut receiver = GameCaptureReceiver::open_v2(session.path(), 0).unwrap();
        rejected(&mut receiver);
        assert!(receiver.last_v2_frame_info().is_none());
    }
}

#[test]
fn wire_v2_validates_sizes_formats_and_first_error() {
    let valid = cpu(2, 1, 3, 2, 3, 16, 1);
    let mut broken = valid;
    let faults: [(usize, &[u8], WireError); 16] = [
        (0, b"BAD!", WireError::Magic),
        (4, &[1], WireError::Version),
        (6, &[95], WireError::HeaderSize),
        (84, &[1], WireError::Reserved),
        (16, &[99], WireError::PixelFormat),
        (8, &[0], WireError::Dimensions),
        (24, &[0], WireError::Sequence),
        (20, &[2], WireError::Flags),
        (56, &[99], WireError::GraphicsApi),
        (58, &[99], WireError::ColorSpace),
        (32, &[1], WireError::Handle),
        (40, &[95], WireError::DataOffset),
        (44, &[17], WireError::Stride),
        (48, &[17], WireError::PayloadLength),
        (60, &[0, 0, 0, 0], WireError::SdrWhite),
        (64, &[1], WireError::HdrMetadata),
    ];
    for (offset, bytes, _) in &faults {
        broken[*offset..*offset + bytes.len()].copy_from_slice(bytes);
    }
    wire_error(&broken[..95], 111, WireError::HeaderLength);
    for (offset, bytes, error) in faults {
        wire_error(&broken, 113, error);
        broken[offset..offset + bytes.len()].copy_from_slice(&valid[offset..offset + bytes.len()]);
    }
    for len in [111, 113] {
        wire_error(&broken, len, WireError::FileLength);
    }
    wire_error(&cpu(2, 1, 1, 2, 3, 8, 1), 104, WireError::FormatColorPair);
    wire_error(&descriptor(4, 3, 4, 2), 96, WireError::ApiFlagPair);
    let mut multi = descriptor(4, 3, 1, 2);
    le(&mut multi, 32, 0u64.to_le_bytes());
    multi[40] = 96;
    wire_error(&multi, 96, WireError::FormatColorPair);
    multi[16] = 4;
    wire_error(&multi, 96, WireError::ApiFlagPair);
    multi[56] = 2;
    wire_error(&multi, 96, WireError::Handle);
    le(&mut multi, 32, SHARED.to_le_bytes());
    wire_error(&multi, 96, WireError::DataOffset);
    for (width, height) in [(0, 1), (7681, 4320), (4321, 4321)] {
        wire_error(
            &cpu(width, height, 3, 3, 3, width * 8, 1),
            96,
            WireError::Dimensions,
        );
    }
    for stride in [17, 280] {
        wire_error(
            &cpu(2, 1, 3, 2, 3, stride, 1),
            96 + u64::from(stride),
            WireError::Stride,
        );
    }
    round_trip(cpu(2, 1, 3, 2, 3, 272, 1), 368);
    for (width, height) in [(7680, 4320), (4320, 7680)] {
        round_trip(cpu(width, height, 3, 2, 3, width * 8, 1), 265_420_896);
        let stride = width * 8 + 8;
        wire_error(
            &cpu(width, height, 3, 2, 3, stride, 1),
            96 + u64::from(stride) * u64::from(height),
            WireError::PayloadLength,
        );
    }
    let mut huge = valid;
    le(&mut huge, 48, u64::MAX.to_le_bytes());
    wire_error(&huge, u64::MAX, WireError::PayloadLength);
}

#[test]
fn wire_v2_hdr_metadata_and_reference_white_are_strict() {
    let pq = cpu(1, 1, 4, 2, 2, 4, 1);
    let mut metadata = pq;
    for (offset, word) in [
        (64, 7u32),
        (68, 50),
        (72, 40_000_000),
        (76, 4000),
        (80, 400),
    ] {
        le(&mut metadata, offset, word.to_le_bytes());
    }
    let header = round_trip(metadata, 100);
    assert_eq!(
        (
            header.hdr_metadata_flags,
            header.mastering_min_1e4_nits,
            header.mastering_max_1e4_nits,
            header.max_cll_nits,
            header.max_fall_nits
        ),
        (7, 50, 40_000_000, 4000, 400)
    );
    let mut boundary = metadata;
    le(&mut boundary, 68, 0u32.to_le_bytes());
    le(&mut boundary, 72, 100_000_000u32.to_le_bytes());
    le(&mut boundary, 76, 10_000u32.to_le_bytes());
    le(&mut boundary, 80, 1u32.to_le_bytes());
    round_trip(boundary, 100);
    assert_eq!(round_trip(pq, 100).hdr_metadata_flags, 0);
    for (offset, word) in [
        (64, 8u32),
        (64, 0),
        (68, 40_000_000),
        (72, 100_000_001),
        (76, 0),
        (76, 10_001),
        (80, 0),
        (80, 4001),
    ] {
        let mut bytes = metadata;
        le(&mut bytes, offset, word.to_le_bytes());
        wire_error(&bytes, 100, WireError::HdrMetadata);
    }
    let scrgb = cpu(1, 1, 3, 2, 3, 8, 1);
    let sdr = cpu(1, 1, 1, 2, 1, 4, 1);
    for (mut bytes, len) in [(scrgb, 104), (sdr, 100)] {
        bytes[64..84].copy_from_slice(&metadata[64..84]);
        wire_error(&bytes, len, WireError::HdrMetadata);
    }
    for (mut bytes, len) in [(pq, 100), (scrgb, 104)] {
        for white in [80f32, 203., 1000.] {
            le(&mut bytes, 60, white.to_le_bytes());
            assert_eq!(round_trip(bytes, len).sdr_white_nits, white);
        }
        for white in [
            79.99f32,
            1000.01,
            f32::NEG_INFINITY,
            f32::INFINITY,
            f32::NAN,
        ] {
            le(&mut bytes, 60, white.to_le_bytes());
            wire_error(&bytes, len, WireError::SdrWhite);
        }
    }
    assert_eq!(round_trip(sdr, 100).sdr_white_nits.to_bits(), 0);
    for white in [203f32, -0.0] {
        let mut bytes = sdr;
        le(&mut bytes, 60, white.to_le_bytes());
        wire_error(&bytes, 100, WireError::SdrWhite);
    }

    let root = Temp::new();
    let session = root.session();
    let mut receiver = GameCaptureReceiver::open_v2(session.path(), 0).unwrap();
    let pixel = pq_pixel([594; 3], 3);
    write_slot(&session, 0, &pq, &pixel);
    let first = receive(&mut receiver, 1, 1);
    le(&mut metadata, 24, 2u64.to_le_bytes());
    write_slot(&session, 1, &metadata, &pixel);
    let second = receive(&mut receiver, 1, 1);
    near(&first, &[225, 225, 225, 255]);
    assert_eq!(first, second);
}

fn manifest(path: &str) -> Value {
    json!({
        "file_format_version": "1.1.0",
        "layer": {
            "name": "VK_LAYER_FLAT_STREAM_capture",
            "type": "GLOBAL",
            "library_path": path,
            "api_version": "1.3.0",
            "implementation_version": "1",
            "description": "Flat Stream game capture",
            "functions": {
                "vkNegotiateLoaderLayerInterfaceVersion": "FlatStreamNegotiateLoaderLayerInterfaceVersion"
            },
            "enable_environment": { "FLAT_STREAM_VK_CAPTURE_ENABLE": "1" },
            "disable_environment": { "FLAT_STREAM_VK_CAPTURE_DISABLE": "1" }
        }
    })
}

const DLL_PATH: &str = r"C:\FlatStream SDK\ゲーム\VkLayerFlatStreamCapture.dll";

#[test]
fn vulkan_manifest_json_round_trips_exact_profile() {
    let expected = r#"{
  "file_format_version": "1.1.0",
  "layer": {
    "name": "VK_LAYER_FLAT_STREAM_capture",
    "type": "GLOBAL",
    "library_path": "C:\\FlatStream SDK\\ゲーム\\VkLayerFlatStreamCapture.dll",
    "api_version": "1.3.0",
    "implementation_version": "1",
    "description": "Flat Stream game capture",
    "functions": {
      "vkNegotiateLoaderLayerInterfaceVersion": "FlatStreamNegotiateLoaderLayerInterfaceVersion"
    },
    "enable_environment": {
      "FLAT_STREAM_VK_CAPTURE_ENABLE": "1"
    },
    "disable_environment": {
      "FLAT_STREAM_VK_CAPTURE_DISABLE": "1"
    }
  }
}
"#;
    let bytes = generate_vulkan_layer_manifest(DLL_PATH).unwrap();
    assert_eq!(bytes, expected.as_bytes());
    assert_eq!(generate_vulkan_layer_manifest(DLL_PATH).unwrap(), bytes);
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap(),
        manifest(DLL_PATH)
    );
    validate_vulkan_layer_manifest(&bytes).unwrap();
    let reversed = format!(
        " \r\n{{\"layer\":{},\"file_format_version\":\"1.1.0\"}}\t ",
        manifest(DLL_PATH)["layer"]
    );
    validate_vulkan_layer_manifest(reversed.as_bytes()).unwrap();
    for path in [
        r"z:\%Unexpanded%\Layer.DlL",
        &format!("C:\\{}.dll", "x".repeat(1017)),
    ] {
        validate_vulkan_layer_manifest(&generate_vulkan_layer_manifest(path).unwrap()).unwrap();
    }
}

fn manifest_error(result: Result<(), ManifestError>, expected: ManifestError, text: &str) {
    let error = result.unwrap_err();
    assert_eq!(error, expected);
    assert_eq!(error.to_string(), text);
}

#[test]
fn vulkan_manifest_rejects_untrusted_input_without_echo() {
    const JSON: &str = "VULKAN_LAYER_INVALID_JSON";
    const PROFILE: &str = "VULKAN_LAYER_INVALID_PROFILE";
    const PATH: &str = "VULKAN_LAYER_INVALID_LIBRARY_PATH";
    let too_long = format!("C:\\{}.dll", "x".repeat(1018));
    for path in [
        "",
        r"private-account.dll",
        r"C:private-account.dll",
        r"\\private-account\dir\file.dll",
        r"\\?\C:\private-account.dll",
        r"\\.\C:\private-account.dll",
        r"C:/private-account.dll",
        r"C:\private-account.dll:stream",
        r"C:\dir\..\private-account.dll",
        r"C:\dir\.\private-account.dll",
        r"C:\dir.\private-account.dll",
        r"C:\dir \private-account.dll",
        r"C:\private-account.dll.",
        r"C:\private-account.dll ",
        r"C:\dir\\private-account.dll",
        r"C:\dir\private-account.dll\",
        r"C:\private-account\.dll",
        r"C:\private-account.exe",
        r"C:\NUL.dll",
        r"C:\CON.txt\a.dll",
        r"C:\CONIN$\a.dll",
        r"C:\CONOUT$.dll",
        r"C:\COM1.dll",
        r"C:\LPT9.dll",
        r"C:\COM¹.dll",
        r"C:\LPT².dll",
        r"C:\LPT³.dll",
        r"C:\PRN.dll",
        r"C:\AUX.dll",
        &too_long,
    ] {
        manifest_error(
            generate_vulkan_layer_manifest(path).map(|_| ()),
            ManifestError::LibraryPath,
            PATH,
        );
        manifest_error(
            validate_vulkan_layer_manifest(manifest(path).to_string().as_bytes()),
            ManifestError::LibraryPath,
            PATH,
        );
    }
    for c in [
        '\0', '\n', '\u{001f}', '\u{007f}', '\u{009f}', '\u{00ad}', '\u{061c}', '\u{180e}',
        '\u{200b}', '\u{200f}', '\u{2028}', '\u{202e}', '\u{2060}', '\u{206f}', '\u{feff}',
        '\u{fff9}', '\u{fffa}', '\u{fffb}', '\u{fffe}', '\u{ffff}', '"', '<', '>', '|', '?', '*',
    ] {
        let path = format!("C:\\private{c}account.dll");
        manifest_error(
            generate_vulkan_layer_manifest(&path).map(|_| ()),
            ManifestError::LibraryPath,
            PATH,
        );
        manifest_error(
            validate_vulkan_layer_manifest(manifest(&path).to_string().as_bytes()),
            ManifestError::LibraryPath,
            PATH,
        );
    }

    let valid = manifest(DLL_PATH).to_string();
    let bad_path_only = manifest("private-account.dll").to_string();
    let mut bom = vec![0xef, 0xbb, 0xbf];
    bom.extend_from_slice(valid.as_bytes());
    let mut oversized = valid.clone().into_bytes();
    oversized.resize(8193, b' ');
    for input in [
        bom, oversized, vec![0xff],
        format!("{{\"private\":{}0{}}}", "{\"child\":".repeat(8), "}".repeat(8)).into_bytes(),
        format!("{valid} true").into_bytes(),
        valid.replace("ゲーム", r"\ud800").into_bytes(),
        valid.replace("ゲーム", r"\udfff").into_bytes(),
        format!("{{\"file_format_version\":0,{}", &bad_path_only[1..]).into_bytes(),
        bad_path_only.replace("\"name\":", r#""n\u0061me":0,"name":"#).into_bytes(),
        bad_path_only.replace("\"vkNegotiateLoaderLayerInterfaceVersion\":", r#""vkNegotiateLoaderLayerInterfaceVersio\u006e":0,"vkNegotiateLoaderLayerInterfaceVersion":"#).into_bytes(),
        bad_path_only.replace("\"FLAT_STREAM_VK_CAPTURE_ENABLE\":", r#""FLAT_STREAM_VK_CAPTURE_ENABL\u0045":0,"FLAT_STREAM_VK_CAPTURE_ENABLE":"#).into_bytes(),
        bad_path_only.replace("\"FLAT_STREAM_VK_CAPTURE_DISABLE\":", r#""FLAT_STREAM_VK_CAPTURE_DISABL\u0045":0,"FLAT_STREAM_VK_CAPTURE_DISABLE":"#).into_bytes(),
    ] {
        manifest_error(validate_vulkan_layer_manifest(&input), ManifestError::Json, JSON);
    }
    let mut exact_limit = valid.into_bytes();
    exact_limit.resize(8192, b' ');
    validate_vulkan_layer_manifest(&exact_limit).unwrap();

    for (pointer, key) in [
        ("", "layer"),
        ("", "file_format_version"),
        ("/layer", "name"),
        ("/layer", "type"),
        ("/layer", "library_path"),
        ("/layer", "api_version"),
        ("/layer", "implementation_version"),
        ("/layer", "description"),
        ("/layer", "functions"),
        ("/layer", "enable_environment"),
        ("/layer", "disable_environment"),
        ("/layer/functions", "vkNegotiateLoaderLayerInterfaceVersion"),
        ("/layer/enable_environment", "FLAT_STREAM_VK_CAPTURE_ENABLE"),
        (
            "/layer/disable_environment",
            "FLAT_STREAM_VK_CAPTURE_DISABLE",
        ),
    ] {
        for mutation in [
            None,
            Some(Value::Null),
            Some(json!(1)),
            Some(json!("private-account")),
        ] {
            let mut object = manifest("private-account.dll");
            let members = object
                .pointer_mut(pointer)
                .unwrap()
                .as_object_mut()
                .unwrap();
            match mutation {
                None => {
                    members.remove(key);
                }
                Some(value) if key == "library_path" && value.is_string() => continue,
                Some(value) => {
                    members.insert(key.into(), value);
                }
            }
            manifest_error(
                validate_vulkan_layer_manifest(object.to_string().as_bytes()),
                ManifestError::Profile,
                PROFILE,
            );
        }
    }
    for pointer in [
        "",
        "/layer",
        "/layer/functions",
        "/layer/enable_environment",
        "/layer/disable_environment",
    ] {
        let mut object = manifest("private-account.dll");
        object.pointer_mut(pointer).unwrap()["private-account"] = json!(true);
        manifest_error(
            validate_vulkan_layer_manifest(object.to_string().as_bytes()),
            ManifestError::Profile,
            PROFILE,
        );
    }
}

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let parent = fs::canonicalize(std::env::temp_dir()).unwrap();
        loop {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!("flat-gc-v2-{}-{n}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("could not create temp root: {error}"),
            }
        }
    }

    fn session(&self) -> GameCaptureSessionDir {
        GameCaptureSessionDir::create(&self.0).unwrap()
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn slot(session: &GameCaptureSessionDir, index: u64) -> PathBuf {
    session.path().join(format!("slot-{index}.fsgc"))
}

fn write_slot(session: &GameCaptureSessionDir, index: u64, header: &[u8], pixels: &[u8]) {
    let tmp = session.path().join(format!("slot-{index}.tmp"));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp).unwrap();
    file.write_all(header).unwrap();
    file.write_all(pixels).unwrap();
    file.sync_all().unwrap();
    drop(file);
    fs::rename(tmp, slot(session, index)).unwrap();
}

fn receive(receiver: &mut GameCaptureReceiver, width: u32, height: u32) -> Vec<u8> {
    let mut pixels = None;
    assert!(receiver
        .receive(WAIT, &mut |view| {
            assert!(matches!(view.format, NativePixelFormat::Rgba8));
            assert_eq!(
                (view.width, view.height, view.stride),
                (width, height, width as usize * 4)
            );
            assert_eq!(view.data.len(), (width * height * 4) as usize);
            assert!(
                pixels.replace(view.data.to_vec()).is_none(),
                "duplicate callback"
            );
        })
        .unwrap());
    pixels.unwrap()
}

fn rejected(receiver: &mut GameCaptureReceiver) {
    assert!(matches!(
        receiver.receive(Duration::ZERO, &mut |_| panic!("invalid frame delivered")),
        Err(TextureShareError::InvalidFrame(_))
    ));
}

fn no_frame(receiver: &mut GameCaptureReceiver) {
    assert!(!receiver
        .receive(Duration::from_millis(20), &mut |_| panic!(
            "frame redelivered"
        ))
        .unwrap());
}

struct Helper {
    child: Child,
    input: ChildStdin,
    output: Receiver<Vec<u8>>,
    stderr: Option<thread::JoinHandle<Vec<u8>>>,
}

impl Helper {
    fn spawn(session: &GameCaptureSessionDir, tail: &[&str]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_flat_game_capture_helper"))
            .arg("--stdio")
            .arg("--session-dir")
            .arg(session.path())
            .args(tail)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let mut stderr = child.stderr.take().unwrap();
        let (sender, output) = mpsc::channel();
        thread::spawn(move || loop {
            let mut line = Vec::new();
            if reader.read_until(b'\n', &mut line).unwrap() == 0 || sender.send(line).is_err() {
                break;
            }
        });
        let stderr = thread::spawn(move || {
            let mut bytes = Vec::new();
            io::Read::read_to_end(&mut stderr, &mut bytes).unwrap();
            bytes
        });
        Self {
            child,
            input,
            output,
            stderr: Some(stderr),
        }
    }

    fn exchange(&mut self, id: u32, method: &str, params: Value, reply: Value, crlf: bool) {
        let request = json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params});
        let ending = if crlf { "\r\n" } else { "\n" };
        let request = format!("{request}{ending}");
        self.input.write_all(request.as_bytes()).unwrap();
        self.input.flush().unwrap();
        let line = self.output.recv_timeout(WAIT).expect("helper reply");
        assert_eq!(line.last(), Some(&b'\n'));
        assert_eq!(serde_json::from_slice::<Value>(&line).unwrap(), reply);
    }

    fn ok(&mut self, id: u32, method: &str, params: Value, result: Value) {
        self.exchange(
            id,
            method,
            params,
            json!({"jsonrpc":"2.0","id":id,"result":result}),
            false,
        );
    }

    fn error(&mut self, id: u32, method: &str, params: Value, code: i32, message: &str) {
        self.exchange(
            id,
            method,
            params,
            json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}}),
            false,
        );
    }

    fn hello(&mut self, version: u32, crlf: bool) {
        let transport = if version == 2 {
            "file_ring_v2"
        } else {
            "file_ring_v1"
        };
        self.exchange(1, "Hello", json!({"protocolVersion":version}), json!({
            "jsonrpc":"2.0","id":1,
            "result":{"protocolVersion":version,"transport":transport,"slotCount":3,"synthetic":true}
        }), crlf);
    }

    fn status(&mut self, id: u32, phase: &str, seq: u64) {
        self.ok(
            id,
            "Status",
            json!({}),
            json!({"phase":phase,"frameSeq":seq}),
        );
    }

    fn attach(&mut self, id: u32) {
        self.ok(id, "AttachTarget", json!({"target":"synthetic"}), json!({}));
    }

    fn shutdown(&mut self, id: u32) {
        self.ok(id, "Shutdown", json!({}), json!({}));
        self.finish(0);
    }

    fn finish(&mut self, code: i32) {
        let deadline = Instant::now() + WAIT;
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "helper did not exit");
            thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(status.code(), Some(code));
        assert_eq!(
            self.output.recv_timeout(WAIT),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
        let stderr = self.stderr.take().unwrap().join().unwrap();
        let stderr = String::from_utf8_lossy(&stderr);
        assert!(!stderr.contains("phase5a2-private"));
        assert!(!stderr.contains("flat-gc-v2-"));
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

const V1: &[&str] = &["--synthetic"];
const V2: &[&str] = &["--synthetic", "--wire-v2"];
const PUBLISH: &str = "PublishSyntheticFrameV2";

#[test]
fn helper_v2_is_explicit_and_preserves_v1_rpc() {
    let root = Temp::new();
    for (cli, wrong_version) in [(V1, 2), (V2, 1)] {
        let session = root.session();
        let mut helper = Helper::spawn(&session, cli);
        helper.error(
            1,
            "Hello",
            json!({"protocolVersion":wrong_version}),
            -32004,
            "UNSUPPORTED_VERSION",
        );
        helper.finish(1);
    }
    for tail in [
        &["--wire-v2", "--synthetic"][..],
        &["--wire-v2"],
        &["--synthetic", "--wire-v2", "--phase5a2-private"],
    ] {
        Helper::spawn(&root.session(), tail).finish(2);
    }
    let session = root.session();
    let mut old = Helper::spawn(&session, V1);
    old.hello(1, false);
    old.attach(2);
    old.error(3, PUBLISH, json!({}), -32601, "METHOD_NOT_FOUND");
    old.shutdown(4);

    let session = root.session();
    let mut helper = Helper::spawn(&session, V2);
    helper.hello(2, true);
    helper.error(2, PUBLISH, json!({"bad":true}), -32001, "INVALID_STATE");
    helper.attach(3);
    helper.error(
        4,
        "PublishSyntheticFrame",
        json!({}),
        -32601,
        "METHOD_NOT_FOUND",
    );
    helper.error(
        5,
        "AttachTarget",
        json!({"bad":true}),
        -32001,
        "INVALID_STATE",
    );
    helper.status(6, "attached", 0);
    helper.ok(7, "Detach", json!({}), json!({}));
    helper.status(8, "ready", 0);
    helper.attach(9);
    helper.shutdown(10);

    for (id, method) in [(1, "Status"), (2, "Hello")] {
        let session = root.session();
        let mut helper = Helper::spawn(&session, V2);
        helper.hello(2, false);
        helper.error(
            id,
            method,
            json!({"protocolVersion":2}),
            -32600,
            "INVALID_REQUEST",
        );
        helper.finish(1);
    }
    let session = root.session();
    let mut helper = Helper::spawn(&session, V2);
    helper.error(
        1,
        "Hello",
        json!({"protocolVersion":"2"}),
        -32602,
        "INVALID_PARAMS",
    );
    helper.ok(
        2,
        "Hello",
        json!({"protocolVersion":2}),
        json!({
            "protocolVersion":2,"transport":"file_ring_v2","slotCount":3,"synthetic":true
        }),
    );
    helper.shutdown(3);
}

fn half_pixel(channels: [u16; 4]) -> [u8; 8] {
    let mut bytes = [0; 8];
    for (index, channel) in channels.into_iter().enumerate() {
        le(&mut bytes, index * 2, channel.to_le_bytes());
    }
    bytes
}

fn pq_pixel([r, g, b]: [u16; 3], alpha: u32) -> [u8; 4] {
    (u32::from(r) | u32::from(g) << 10 | u32::from(b) << 20 | alpha << 30).to_le_bytes()
}

fn synthetic_params(api: &str, format: &str, color: &str) -> Value {
    json!({"width":6,"height":2,"pixelFormat":format,"graphicsApi":api,"colorSpace":color})
}

fn synthetic_raw(format: u32, seq: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    for y in 0..2 {
        for x in 0..6 {
            let r = (seq + x as u64) as u8;
            let g = 0x40 + y;
            match format {
                1 => bytes.extend_from_slice(&[r, g, 0xc0, 0xff]),
                2 => bytes.extend_from_slice(&[0xc0, g, r, 0xff]),
                3 => bytes.extend_from_slice(&half_pixel([HALF[x], HALF[x], HALF[x], 0x3c00])),
                4 => bytes.extend_from_slice(&pq_pixel([PQ[x]; 3], 3)),
                _ => unreachable!(),
            }
        }
    }
    bytes
}

fn assert_publication(
    session: &GameCaptureSessionDir,
    seq: u64,
    api: u16,
    format: u32,
    color: u16,
    white: f32,
) {
    let stride = if format == 3 { 48 } else { 24 };
    let mut expected = cpu(6, 2, format, api, color, stride, seq);
    le(&mut expected, 60, white.to_le_bytes());
    let bytes = fs::read(slot(session, (seq - 1) % 3)).unwrap();
    assert_eq!(&bytes[..96], expected.as_slice());
    assert_eq!(&bytes[96..], synthetic_raw(format, seq).as_slice());
}

fn ring(session: &GameCaptureSessionDir) -> Vec<Option<Vec<u8>>> {
    let mut names: Vec<_> = fs::read_dir(session.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names.sort();
    assert!(names
        .iter()
        .all(|name| ["slot-0.fsgc", "slot-1.fsgc", "slot-2.fsgc"]
            .iter()
            .any(|slot| name == *slot)));
    (0..3)
        .map(|index| match fs::read(slot(session, index)) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => panic!("slot read failed: {error}"),
        })
        .collect()
}

#[test]
fn helper_v2_publishes_all_api_format_pairs() {
    let root = Temp::new();
    let session = root.session();
    let mut helper = Helper::spawn(&session, V2);
    helper.hello(2, false);
    let empty = ring(&session);
    helper.error(
        2,
        "AttachTarget",
        json!({"target":"window","sourceSpec":"wgc:window:0x1a"}),
        -32602,
        "INVALID_PARAMS",
    );
    helper.status(3, "ready", 0);
    assert_eq!(ring(&session), empty);
    helper.attach(4);
    let mut id = 5;
    let mut seq = 0;
    for (api, api_tag) in [("dx11", 1), ("dx12", 2), ("vulkan", 3)] {
        for (format, format_tag, color, color_tag, white) in [
            ("rgba8", 1, "sdr_srgb", 1, 0.),
            ("bgra8", 2, "sdr_srgb", 1, 0.),
            ("rgba16_float", 3, "hdr_scrgb_linear", 3, 203.),
            ("rgb10a2_unorm", 4, "hdr10_pq", 2, 203.),
        ] {
            seq += 1;
            helper.ok(
                id,
                PUBLISH,
                synthetic_params(api, format, color),
                json!({"frameSeq":seq}),
            );
            assert_publication(&session, seq, api_tag, format_tag, color_tag, white);
            id += 1;
        }
    }
    for (format, tag, color, color_tag) in [
        ("rgba16_float", 3, "hdr_scrgb_linear", 3),
        ("rgb10a2_unorm", 4, "hdr10_pq", 2),
    ] {
        for white in [80., 1000.] {
            let mut params = synthetic_params("dx12", format, color);
            params["sdrWhiteNits"] = json!(white);
            seq += 1;
            helper.ok(id, PUBLISH, params, json!({"frameSeq":seq}));
            assert_publication(&session, seq, 2, tag, color_tag, white);
            id += 1;
        }
    }
    let hdr = synthetic_params("dx12", "rgb10a2_unorm", "hdr10_pq");
    let sdr = synthetic_params("dx12", "rgba8", "sdr_srgb");
    let before = ring(&session);
    for (base, key, value) in [
        (&hdr, "extra", json!("phase5a2-private")),
        (&hdr, "sdrWhiteNits", Value::Null),
        (&hdr, "sdrWhiteNits", json!("203")),
        (&hdr, "sdrWhiteNits", json!(79.99)),
        (&hdr, "sdrWhiteNits", json!(1000.01)),
        (&sdr, "sdrWhiteNits", json!(203)),
        (&hdr, "pixelFormat", json!("rgba8")),
        (&hdr, "width", json!(0)),
        (&hdr, "height", json!(7681)),
        (&hdr, "graphicsApi", json!("DX12")),
    ] {
        let mut params = base.clone();
        params[key] = value;
        helper.error(id, PUBLISH, params, -32602, "INVALID_PARAMS");
        id += 1;
        helper.status(id, "attached", seq);
        id += 1;
        assert_eq!(ring(&session), before);
    }
    let mut receiver = GameCaptureReceiver::open_v2(session.path(), seq).unwrap();
    for _ in 0..5 {
        seq += 1;
        helper.ok(id, PUBLISH, sdr.clone(), json!({"frameSeq":seq}));
        assert_publication(&session, seq, 2, 1, 1, 0.);
        id += 1;
    }
    assert_eq!(receive(&mut receiver, 6, 2), synthetic_raw(1, seq));
    no_frame(&mut receiver);
    helper.ok(id, "Detach", json!({}), json!({}));
    helper.status(id + 1, "ready", 0);
    helper.attach(id + 2);
    helper.ok(id + 3, PUBLISH, sdr, json!({"frameSeq":seq+1}));
    assert_publication(&session, seq + 1, 2, 1, 1, 0.);
    helper.shutdown(id + 4);
}

fn near(actual: &[u8], expected: &[u8]) {
    assert_eq!(actual.len(), expected.len());
    for (index, (&a, &e)) in actual.iter().zip(expected).enumerate() {
        if index % 4 == 3 || e == 0 {
            assert_eq!(a, e, "channel {index}");
        } else {
            assert!(a.abs_diff(e) <= 1, "channel {index}: {a} vs {e}");
        }
    }
}

fn tone_pq(codes: [u16; 3], alpha: u32, white: f32) -> [u8; 4] {
    tone_map_game_hdr_pixel(
        Format::Rgb10a2Unorm,
        Color::Hdr10Pq,
        &pq_pixel(codes, alpha),
        white,
    )
    .unwrap()
}

fn tone_half(channels: [u16; 4], white: f32) -> [u8; 4] {
    tone_map_game_hdr_pixel(
        Format::Rgba16Float,
        Color::HdrScRgbLinear,
        &half_pixel(channels),
        white,
    )
    .unwrap()
}

#[test]
fn hdr_reference_white_and_highlights_match_numeric_oracle() {
    for (white, gray) in [
        (80., [0, 225, 234, 248, 253, 254]),
        (203., DEFAULT_GRAY),
        (1000., [0, 69, 109, 225, 238, 246]),
    ] {
        let mut previous = [0; 2];
        for (index, expected) in gray.into_iter().enumerate() {
            let pq = tone_pq([PQ[index]; 3], 3, white);
            let half = tone_half([HALF[index], HALF[index], HALF[index], 0x3c00], white);
            assert_eq!(tone_pq([PQ[index]; 3], 3, white), pq);
            assert_eq!(
                tone_half([HALF[index], HALF[index], HALF[index], 0x3c00], white),
                half
            );
            for (format, pixel) in [pq, half].into_iter().enumerate() {
                near(&pixel, &[expected, expected, expected, 255]);
                if index >= 3 {
                    assert_eq!([pixel[0]; 3], pixel[..3]);
                    assert!(pixel[0] > previous[format] && pixel[0] <= 254);
                }
                previous[format] = pixel[0];
            }
            for (a, b) in pq.into_iter().zip(half) {
                assert!(a.abs_diff(b) <= 1);
            }
        }
    }
    for (format, color, bytes) in [
        (Format::Rgb10a2Unorm, Color::Hdr10Pq, vec![0; 4]),
        (Format::Rgba16Float, Color::HdrScRgbLinear, vec![0; 8]),
    ] {
        for white in [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            -0.,
            79.99,
            1000.01,
        ] {
            assert_eq!(
                tone_map_game_hdr_pixel(format, color, &bytes, white).unwrap_err(),
                GameToneMapError::SdrWhite
            );
        }
        for size in [bytes.len() - 1, bytes.len() + 1] {
            assert_eq!(
                tone_map_game_hdr_pixel(format, color, &vec![0; size], f32::NAN).unwrap_err(),
                GameToneMapError::Input
            );
        }
        assert_eq!(
            tone_map_game_hdr_pixel(Format::Rgba8, color, &bytes, 203.).unwrap_err(),
            GameToneMapError::Input
        );
    }
}

#[test]
fn hdr_bt2020_matrix_and_alpha_are_numerically_verified() {
    for (codes, rgb) in [
        ([594, 0, 0], [229, 0, 0]),
        ([0, 594, 0], [0, 226, 0]),
        ([0, 0, 594], [0, 0, 226]),
        ([594, 769, 497], [0, 241, 0]),
        ([769, 594, 769], [244, 69, 213]),
    ] {
        let mut reference = None;
        for (alpha, expected) in [0, 85, 170, 255].into_iter().enumerate() {
            let a = tone_pq(codes, alpha as u32, 203.);
            near(&a, &[rgb[0], rgb[1], rgb[2], expected]);
            if let Some(prior) = reference {
                assert_eq!([a[0], a[1], a[2]], prior);
            }
            reference = Some([a[0], a[1], a[2]]);
        }
    }
}

#[test]
fn hdr_scrgb_poison_values_are_sanitized() {
    let poison = [0x7e00, 0xfc00, 0x7c00, 0x3800];
    near(&tone_half(poison, 203.), &[0, 0, 253, 128]);
    for bits in [
        0x7e00, 0x7d01, 0xfc00, 0xbc00, 0x8000, 0x0001, 0x03ff, 0x0400,
    ] {
        assert_eq!(
            tone_half([bits, bits, bits, bits], 203.),
            [0; 4],
            "half bits {bits:#06x}"
        );
    }
    let clipped = tone_half([0x57d0; 4], 203.);
    near(&clipped, &[253, 253, 253, 255]);
    assert_eq!(tone_half([0x7bff; 4], 203.), clipped);
    assert_eq!(tone_half([0x7c00; 4], 203.), clipped);
    let rgb = tone_half([0x3c00, 0x4113, 0x4a40, 0x3c00], 203.);
    for (bits, alpha) in [
        (0x7e00, 0),
        (0x7d01, 0),
        (0xfc00, 0),
        (0xbc00, 0),
        (0x8000, 0),
        (0x0001, 0),
        (0x3800, 128),
        (0x3c00, 255),
        (0x4000, 255),
        (0x7bff, 255),
        (0x7c00, 255),
    ] {
        assert_eq!(
            tone_half([0x3c00, 0x4113, 0x4a40, bits], 203.),
            [rgb[0], rgb[1], rgb[2], alpha]
        );
    }

    let root = Temp::new();
    let session = root.session();
    let mut pixels = half_pixel(poison).to_vec();
    pixels.extend(half_pixel([0x4113, 0x4113, 0x4113, 0x3c00]));
    write_slot(&session, 0, &cpu(2, 1, 3, 2, 3, 16, 1), &pixels);
    let mut receiver = GameCaptureReceiver::open_v2(session.path(), 0).unwrap();
    near(
        &receive(&mut receiver, 2, 1),
        &[0, 0, 253, 128, 225, 225, 225, 255],
    );
}

#[test]
fn receiver_v2_normalizes_tight_rows_preserves_sdr_and_advances_cursor_on_success() {
    let root = Temp::new();
    let session = root.session();
    let mut receiver = GameCaptureReceiver::open_v2(session.path(), 0).unwrap();
    let legacy = GameCaptureReceiver::open(session.path(), 0).unwrap();
    assert!(legacy.last_v2_frame_info().is_none());
    assert!(receiver.last_v2_frame_info().is_none());
    no_frame(&mut receiver);

    let rgba = [11, 20, 33, 0, 9, 2, 7, 80, 3, 6, 86, 9, 1, 0, 42, 255];
    for (seq, format, api, color, expected_api, expected_color) in [
        (1, 1, 1, 1, Api::Dx11, Color::SdrSrgb),
        (2, 2, 2, 1, Api::Dx12, Color::SdrSrgb),
        (3, 3, 2, 3, Api::Dx12, Color::HdrScRgbLinear),
        (4, 4, 3, 2, Api::Vulkan, Color::Hdr10Pq),
    ] {
        let bpp = if format == 3 { 8 } else { 4 };
        let stride = 3 * bpp;
        let header = cpu(2, 2, format, api, color, stride, seq);
        let mut payload = Vec::new();
        for row in 0..2 {
            for col in 0..2 {
                let index = row * 2 + col;
                match format {
                    1 | 2 => {
                        let [r, g, b, a] = rgba[index * 4..index * 4 + 4].try_into().unwrap();
                        payload.extend(if format == 1 {
                            [r, g, b, a]
                        } else {
                            [b, g, r, a]
                        });
                    }
                    3 => {
                        payload.extend(half_pixel([HALF[index], HALF[index], HALF[index], 0x3800]))
                    }
                    4 => payload.extend(pq_pixel([PQ[index]; 3], 2)),
                    _ => unreachable!(),
                }
            }
            payload.extend(vec![0xa0 + row as u8; bpp as usize]);
        }
        write_slot(&session, (seq - 1) % 3, &header, &payload);
        if seq == 4 {
            write_slot(
                &session,
                1,
                &cpu(2, 2, 4, 3, 2, stride, 5),
                &payload[..payload.len() - 1],
            );
        }
        let pixels = receive(&mut receiver, 2, 2);
        if color == 1 {
            assert_eq!(pixels, rgba);
        } else {
            let alpha = if format == 3 { 128 } else { 170 };
            near(
                &pixels,
                &[
                    0, 0, 0, alpha, 148, 148, 148, alpha, 225, 225, 225, alpha, 240, 240, 240,
                    alpha,
                ],
            );
        }
        let info = receiver.last_v2_frame_info().unwrap();
        assert_eq!(
            (
                info.frame_seq,
                info.graphics_api,
                info.color_space,
                info.sdr_white_nits
            ),
            (
                seq,
                expected_api,
                expected_color,
                (color != 1).then_some(203.)
            )
        );
        if seq < 4 {
            no_frame(&mut receiver);
        }
    }
    rejected(&mut receiver);
    assert_eq!(receiver.last_v2_frame_info().unwrap().frame_seq, 4);
    write_slot(&session, 2, &cpu(2, 2, 1, 1, 1, 8, 5), &rgba);
    rejected(&mut receiver);
    assert_eq!(receiver.last_v2_frame_info().unwrap().frame_seq, 4);
    fs::remove_file(slot(&session, 1)).unwrap();
    write_slot(&session, 1, &v1_bgra(), &rgba);
    rejected(&mut receiver);
    assert_eq!(receiver.last_v2_frame_info().unwrap().frame_seq, 4);
    fs::remove_file(slot(&session, 2)).unwrap();
    write_slot(&session, 1, &cpu(2, 2, 1, 1, 1, 8, 5), &rgba);
    assert_eq!(receive(&mut receiver, 2, 2), rgba);
    assert_eq!(receiver.last_v2_frame_info().unwrap().frame_seq, 5);
    no_frame(&mut receiver);
    write_slot(&session, 2, &cpu(2, 2, 1, 1, 1, 8, 5), &rgba);
    let result = receiver.receive(Duration::ZERO, &mut |_| panic!("duplicate frame"));
    assert!(matches!(
        result,
        Ok(false) | Err(TextureShareError::InvalidFrame(_))
    ));
    assert_eq!(receiver.last_v2_frame_info().unwrap().frame_seq, 5);
}

#[cfg(windows)]
mod windows_fixture {
    use super::*;
    use std::path::Path;

    // S8 build-fixtures.ps1 supplies the owned GPU harness. Its test CLI drives the
    // producer and broker as separate children. NDJSON observations are emitted
    // after each Present or terminal event. A newline from the observer releases
    // the next Present so the test can read the actual broker slot before wrap.
    // Run unelevated. VK_IMPLICIT_LAYER_PATH requires Loader >= 1.3.295:
    // https://github.com/KhronosGroup/Vulkan-Loader/blob/v1.3.295/loader/vk_loader_platform.h
    const HARNESS: &str = "flat_game_capture_native_fixture.exe";
    const LAYER_DLL: &str = "VkLayerFlatStreamCapture.dll";
    const CAPTURE_LAYER: &str = "VK_LAYER_FLAT_STREAM_capture";
    const VALIDATION_LAYER: &str = "VK_LAYER_KHRONOS_validation";

    struct Native {
        child: Child,
        stdin: ChildStdin,
        records: Receiver<Value>,
    }

    impl Native {
        fn launch(
            directory: &Path,
            session: &GameCaptureSessionDir,
            case: &str,
            config: Value,
        ) -> Self {
            let harness = directory.join(HARNESS);
            assert!(
                harness.is_file(),
                "missing {HARNESS} from build-fixtures.ps1"
            );
            let mut command = Command::new(&harness);
            command
                .arg("--session-dir")
                .arg(session.path())
                .arg("--case")
                .arg(case)
                .current_dir(directory)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            for variable in [
                "VK_INSTANCE_LAYERS",
                "VK_LOADER_LAYERS_ENABLE",
                "VK_LOADER_LAYERS_DISABLE",
                "VK_LOADER_LAYERS_ALLOW",
                "VK_ADD_IMPLICIT_LAYER_PATH",
                "VK_IMPLICIT_LAYER_PATH",
                "FLAT_STREAM_VK_CAPTURE_ENABLE",
                "FLAT_STREAM_VK_CAPTURE_DISABLE",
            ] {
                command.env_remove(variable);
            }
            if let Some(path) = config["implicitLayerPath"].as_str() {
                command.env("VK_IMPLICIT_LAYER_PATH", path);
            }
            if let Some(enable) = config["enable"].as_str() {
                command.env("FLAT_STREAM_VK_CAPTURE_ENABLE", enable);
            }
            if let Some(disable) = config["disable"].as_str() {
                command.env("FLAT_STREAM_VK_CAPTURE_DISABLE", disable);
            }
            if config["validation"] == true {
                command.arg("--validation");
            }
            let mut child = command.spawn().expect("start owned native fixture");
            let mut stdin = child.stdin.take().unwrap();
            let mut stderr = child.stderr.take().unwrap();
            let stdout = child.stdout.take().unwrap();
            let (tx, records) = mpsc::channel();
            thread::spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    if tx
                        .send(serde_json::from_str(&line.unwrap()).expect("fixture NDJSON"))
                        .is_err()
                    {
                        break;
                    }
                }
            });
            thread::spawn(move || {
                let mut bytes = Vec::new();
                let _ = io::Read::read_to_end(&mut stderr, &mut bytes);
            });
            writeln!(stdin, "{config}").unwrap();
            stdin.flush().unwrap();
            Self {
                child,
                stdin,
                records,
            }
        }

        fn next(&self, event: &str, timeout: Duration) -> Value {
            let record = self
                .records
                .recv_timeout(timeout)
                .expect("owned fixture observation");
            assert_eq!(record["event"], event);
            record
        }

        fn resume(&mut self) {
            writeln!(self.stdin).unwrap();
            self.stdin.flush().unwrap();
        }

        fn finished(&mut self, timeout: Duration) {
            let deadline = Instant::now() + timeout;
            loop {
                if let Some(status) = self.child.try_wait().unwrap() {
                    assert!(status.success(), "owned fixture exited with {status}");
                    break;
                }
                assert!(Instant::now() < deadline, "owned fixture did not reap");
                thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(
                self.records.recv_timeout(WAIT),
                Err(mpsc::RecvTimeoutError::Disconnected)
            );
        }
    }

    impl Drop for Native {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    fn directory() -> PathBuf {
        let path = PathBuf::from(
            std::env::var_os("FLAT_GAME_CAPTURE_NATIVE_FIXTURE_DIR").expect(
                "FLAT_GAME_CAPTURE_NATIVE_FIXTURE_DIR must point to the build-fixtures.ps1 output",
            ),
        );
        assert!(path.is_absolute() && path.is_dir());
        fs::canonicalize(path).unwrap()
    }

    fn verify_started(run: &Native) -> Value {
        let setup = run.next("started", WAIT);
        assert_eq!(setup["elevated"], false);
        assert_eq!(setup["adapterSoftware"], false);
        let producer = setup["producerPid"].as_u64().unwrap();
        let broker = setup["brokerPid"].as_u64().unwrap();
        assert_ne!(producer, broker);
        assert_ne!(producer, u64::from(run.child.id()));
        assert_ne!(broker, u64::from(run.child.id()));
        assert!(producer > 0 && broker > 0);
        assert_eq!(setup["producerAdapterLuid"], setup["brokerAdapterLuid"]);
        assert!(setup["brokerAdapterLuid"].is_u64());
        setup
    }

    fn same_present(report: &Value) {
        assert_eq!(report["nextPresentCalls"], 1);
        assert!(report["expectedPresentResult"].is_i64());
        assert_eq!(report["presentResult"], report["expectedPresentResult"]);
        assert_eq!(report["presentArgumentsPreserved"], true);
    }

    fn verify_commit(report: &Value, seq: u64) {
        assert_eq!(report["captures"], 1);
        assert_eq!(report["resourceOpened"], true);
        assert_eq!(report["fenceOpened"], true);
        assert_eq!(report["readyValue"], seq);
        assert_eq!(report["commitSequence"], seq);
        assert_eq!(report["ackSequence"], seq);
        assert_eq!(report["ackAfterCommit"], true);
        assert_eq!(report["reusedBeforeFenceCompletion"], false);
    }

    fn verify_pixels(
        receiver: &mut GameCaptureReceiver,
        api: Api,
        seq: u64,
        mode: &str,
        resized: bool,
    ) {
        let (width, height) = if resized { (12, 4) } else { (6, 2) };
        let pixels = receive(receiver, width, height);
        let info = receiver.last_v2_frame_info().unwrap();
        assert_eq!(info.frame_seq, seq);
        assert_eq!(info.graphics_api, api);
        let expected_color = match mode {
            "sdr" => Color::SdrSrgb,
            "hdr10" => Color::Hdr10Pq,
            "scrgb" => Color::HdrScRgbLinear,
            _ => panic!("unknown input format"),
        };
        assert_eq!(info.color_space, expected_color);
        assert_eq!(info.sdr_white_nits, (mode != "sdr").then_some(203.));
        for (index, actual) in pixels.chunks_exact(4).enumerate() {
            let x = index % width as usize;
            let y = index / width as usize;
            if mode == "sdr" {
                assert_eq!(
                    actual,
                    &[17 + 13 * x as u8, 53 + 7 * y as u8, 219 - 9 * x as u8, 255]
                );
            } else {
                let gray = DEFAULT_GRAY[x % 6];
                near(actual, &[gray, gray, gray, 255]);
            }
        }
        eprintln!("native {api:?}: acquired {mode}, {width}x{height}");
    }

    fn native_patterns() -> Value {
        json!({
            "initialDimensions":[6,2], "resizedDimensions":[12,4],
            "pqNeutralCodes":PQ, "scRgbNeutralBits":HALF, "sdrWhiteNits":203,
            "sdrBase":[17,53,219], "sdrStepX":[13,0,-9], "sdrStepY":[0,7,0],
            "opaqueSwapchain":true, "sdrInputAlpha":37, "pqInputAlpha":1, "scRgbInputAlphaBits":0x3800,
        })
    }

    #[test]
    fn native_dx12_uses_present_queue_and_exports_completed_frames() {
        let directory = directory();
        let root = Temp::new();
        let session = root.session();
        let mut run = Native::launch(
            &directory,
            &session,
            "dx12-present",
            json!({
                "patterns":native_patterns(), "presentCalls":["Present","Present1","TEST","Present"],
                "resizeBeforePresent":4, "stallAckAfterPresent":4,
            }),
        );
        let setup = verify_started(&run);
        let hdr = setup["hdrFormat"]
            .as_str()
            .expect("physical DX12 HDR format");
        assert!(matches!(hdr, "scrgb" | "hdr10"));
        let mut receiver = GameCaptureReceiver::open_v2(session.path(), 0).unwrap();
        for (index, (present, mode)) in [
            ("Present", "sdr"),
            ("Present1", hdr),
            ("TEST", hdr),
            ("Present", hdr),
        ]
        .into_iter()
        .enumerate()
        {
            let report = run.next("present", WAIT);
            assert_eq!(report["present"], present);
            same_present(&report);
            if present == "TEST" {
                assert_eq!(report["captures"], 0);
                no_frame(&mut receiver);
            } else {
                let seq = (index + 1).min(3) as u64;
                assert!(report["renderQueueIdentity"].is_u64());
                assert_eq!(
                    report["captureQueueIdentity"],
                    report["renderQueueIdentity"]
                );
                assert_eq!(report["queueMarkerBeforeCopy"], true);
                assert_eq!(report["producerInputAlphaNonOpaque"], true);
                verify_commit(&report, seq);
                verify_pixels(&mut receiver, Api::Dx12, seq, mode, index == 3);
            }
            run.resume();
        }
        let stalled = run.next("ack-timeout", Duration::from_secs(2));
        assert_eq!(stalled["captureSessionEnded"], true);
        assert!(stalled["successfulPresentsAfterStall"].as_u64().unwrap() > 0);
        assert!(stalled["waitMs"].as_u64().unwrap() <= 2000);
        run.finished(Duration::from_secs(2));
    }

    #[test]
    fn native_vulkan_implicit_layer_captures_or_passes_through() {
        let directory = directory();
        let root = Temp::new();
        let dll = directory.join(LAYER_DLL);
        assert!(dll.is_file());
        // Canonicalize the directory for discovery, while the manifest requires
        // drive-absolute spelling without the Windows verbatim prefix.
        let dll = dll.to_str().unwrap().trim_start_matches(r"\\?\");
        let implicit = root.0.join("implicit");
        fs::create_dir(&implicit).unwrap();
        fs::write(
            implicit.join("flat_stream.json"),
            generate_vulkan_layer_manifest(dll).unwrap(),
        )
        .unwrap();
        for (enable, disable, validation, capture) in [
            (None, None, false, false),
            (Some("1"), None, false, true),
            (Some("1"), Some("1"), false, false),
            (Some("1"), Some("0"), false, false),
            (Some("1"), Some(""), false, false),
            (Some("1"), None, true, true),
        ] {
            let session = root.session();
            let mut run = Native::launch(
                &directory,
                &session,
                "vulkan-present",
                json!({
                    "implicitLayerPath":implicit, "enable":enable, "disable":disable,
                    "validation":validation, "patterns":native_patterns(),
                    "presentCases":["sdr","hdr","multiple-swapchains","no-transfer-src"],
                }),
            );
            let setup = verify_started(&run);
            assert_eq!(setup["registryWrites"], 0);
            let loader = setup["loaderVersion"]
                .as_array()
                .expect("[major, minor, patch] from the actual Loader");
            assert_eq!(loader.len(), 3);
            let version: Vec<_> = loader.iter().map(|n| n.as_u64().unwrap()).collect();
            assert!(version.as_slice() >= [1, 3, 295].as_slice());
            let explicit = if validation {
                json!([VALIDATION_LAYER])
            } else {
                json!([])
            };
            assert_eq!(setup["explicitLayers"], explicit);
            let implicit = if capture {
                json!([CAPTURE_LAYER])
            } else {
                json!([])
            };
            assert_eq!(setup["implicitLayers"], implicit);
            assert_eq!(setup["captureNegotiations"], u64::from(capture));
            if validation {
                assert_eq!(setup["validationActive"], true);
            }
            let hdr = setup["hdrFormat"]
                .as_str()
                .expect("physical Vulkan HDR format");
            assert!(matches!(hdr, "scrgb" | "hdr10"));
            let mut receiver = GameCaptureReceiver::open_v2(session.path(), 0).unwrap();
            for (index, case) in ["sdr", "hdr", "multiple-swapchains", "no-transfer-src"]
                .into_iter()
                .enumerate()
            {
                let report = run.next("present", WAIT);
                assert_eq!(report["case"], case);
                same_present(&report);
                assert_eq!(report["originalWaitConsumptions"], 1);
                if capture && index < 2 {
                    assert_eq!(report["copyUsed"], true);
                    assert_eq!(report["blitUsed"], false);
                    assert_eq!(report["producerInputAlphaNonOpaque"], true);
                    verify_commit(&report, index as u64 + 1);
                    verify_pixels(
                        &mut receiver,
                        Api::Vulkan,
                        index as u64 + 1,
                        if index == 0 { "sdr" } else { hdr },
                        false,
                    );
                } else {
                    assert_eq!(report["captures"], 0);
                    assert_eq!(report["originalWaitPassedToPresent"], true);
                    no_frame(&mut receiver);
                }
                run.resume();
            }
            let ended = run.next("ended", WAIT);
            assert_eq!(ended["registryWrites"], 0);
            if validation {
                assert_eq!(ended["validationSyncErrors"], 0);
                assert_eq!(ended["validationLayoutErrors"], 0);
            }
            run.finished(WAIT);
        }
    }

    #[test]
    fn native_bridge_rejects_bad_descriptors_and_reaps_on_exit() {
        let directory = directory();
        let root = Temp::new();
        let mut preamble = *b"FSGN\x02\0\x40\0\0\0\0\0\0\0\0\0";
        let mut corrupt_magic = preamble;
        corrupt_magic[0] = b'X';
        let mut corrupt_version = preamble;
        corrupt_version[4] = 1;
        let mut corrupt_bits = preamble;
        corrupt_bits[6] = 48;
        preamble[6] = 32;
        // The fixture fills the LUID and its own resource/fence values before
        // applying the selected mutation. No external process is opened.
        for (case, config) in [
            ("preamble-magic", json!({"preamble":corrupt_magic})),
            ("preamble-version", json!({"preamble":corrupt_version})),
            ("preamble-process-bits", json!({"preamble":corrupt_bits})),
            (
                "32-bit-shared-upper-bits",
                json!({"preamble":preamble,"fieldOffset":32,"upper32":1}),
            ),
            (
                "32-bit-fence-upper-bits",
                json!({"preamble":preamble,"fieldOffset":88,"upper32":1}),
            ),
            (
                "non-monotonic-sequence",
                json!({"firstSequence":2,"nextSequence":2}),
            ),
            (
                "decreasing-sequence",
                json!({"firstSequence":2,"nextSequence":1}),
            ),
            ("resource-fence-swapped", json!({"swapFields":[32,88]})),
            (
                "dimensions-mismatch",
                json!({"resourceWidth":6,"headerWidth":5}),
            ),
            ("foreign-resource-type", json!({})),
            ("format-mismatch", json!({})),
            ("foreign-luid", json!({})),
            ("ready-not-reached", json!({})),
            ("partial-record-eof", json!({"bytesSent":95})),
            ("target-exit", json!({})),
        ] {
            let session = root.session();
            let mut run = Native::launch(&directory, &session, case, config);
            verify_started(&run);
            let mut receiver = GameCaptureReceiver::open_v2(session.path(), 0).unwrap();
            if matches!(case, "non-monotonic-sequence" | "decreasing-sequence") {
                let report = run.next("present", WAIT);
                verify_commit(&report, 2);
                verify_pixels(&mut receiver, Api::Dx12, 2, "sdr", false);
                run.resume();
            }
            let rejected = run.next("bridge-ended", Duration::from_secs(2));
            assert_eq!(rejected["case"], case);
            assert_eq!(rejected["commitsForBadRecord"], 0);
            assert_eq!(rejected["acksForBadRecord"], 0);
            assert_eq!(rejected["producerReaped"], true);
            assert_eq!(rejected["brokerReaped"], true);
            assert_eq!(rejected["outstandingDuplicatedHandles"], 0);
            assert!(rejected["terminationMs"].as_u64().unwrap() <= 2000);
            let mut delivered = false;
            let result = receiver.receive(Duration::ZERO, &mut |_| delivered = true);
            assert!(!delivered);
            assert!(matches!(
                result,
                Ok(false)
                    | Err(TextureShareError::InvalidFrame(_))
                    | Err(TextureShareError::Backend(_))
            ));
            run.finished(Duration::from_secs(2));
            assert!(
                !session.path().exists() || fs::read_dir(session.path()).unwrap().next().is_none()
            );
        }

        let session = root.session();
        let mut run = Native::launch(
            &directory,
            &session,
            "bridge-recovery",
            json!({"patterns":native_patterns()}),
        );
        verify_started(&run);
        let report = run.next("present", WAIT);
        verify_commit(&report, 1);
        let mut receiver = GameCaptureReceiver::open_v2(session.path(), 0).unwrap();
        verify_pixels(&mut receiver, Api::Dx12, 1, "sdr", false);
        run.resume();
        run.finished(WAIT);
    }
}
