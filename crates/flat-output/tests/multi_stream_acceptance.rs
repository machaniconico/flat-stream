//! A1 Multi-RTMP / Dual Output: flat-output 受け入れテスト(仕様書のみに基づく独立テスト)。

use flat_output::{FfmpegConfig, OutputError};

fn config(width: u32, height: u32) -> FfmpegConfig {
    let mut config = FfmpegConfig::new(width, height, 30);
    config.video_bitrate_kbps = 500;
    config.audio_bitrate_kbps = 96;
    config.preset = "ultrafast".to_string();
    config
}

#[test]
fn stream_config_accepts_portrait_dimensions() {
    for (width, height) in [(1080, 1920), (180, 320), (320, 180), (1920, 1080)] {
        assert!(
            config(width, height).validate().is_ok(),
            "{width}x{height} must be accepted"
        );
    }

    // 奇数寸法は向きを問わず拒否される
    for (width, height) in [(181, 320), (180, 321), (1081, 1920), (1080, 1921), (321, 180), (320, 181)] {
        assert!(
            matches!(
                config(width, height).validate(),
                Err(OutputError::InvalidConfig(_))
            ),
            "{width}x{height} must be rejected"
        );
    }
}
