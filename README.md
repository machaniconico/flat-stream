# flat-stream

OBS Studio の複雑なシーン／ソース／フィルタ階層を排し、**Flat Scene Graph + Magic Move + 3-Bus Audio Matrix + Dual-Canvas Compositor** を単一の Rust コアエンジンとして統合した次世代フラット配信スタジオ。

## 特徴

- **Flat Scene Graph (`flat-core`)**: フラットなレイヤー配列 + `z_index` + プリセット 3 種（GameStream / TalkCamera / TechPresentation）。JSON 保存・復元に対応。
- **Magic Move**: 同一 `layer_id` の Transform（位置・サイズ・透明度・角丸など）を Linear / EaseInOut / Spring で補間。
- **Software Renderer (`flat-render`)**: Pure Rust の RGBA8888 高速ソフトウェアレンダラー。16:9 / 9:16 デュアルレンダリング、自動リフレーミング、角丸、アルファブレンド、ドロップシャドウ、ボックス／ガウシアンぼかし、内蔵ビットマップフォント、PNG/JPEG プレビュー出力。
- **Capture (`flat-capture`)**: `VideoSource` trait + 仮想ソース 3 種（ColorBars / CameraMock / ScreenMock）+ 外部 `ffmpeg` による x11grab / v4l2 / lavfi キャプチャ。
- **Audio (`flat-audio`)**: Monitor / Stream / Record の 3-Bus 独立ルーティングミキサー、DSP プリセット（Off / Talk / Game / Music）、ノイズゲート、コンプレッサー、ソフトリミッター、NaN/Inf クランプ、リアルタイム RMS/Peak dB メーター、仮想音源＆ ffmpeg 音声キャプチャ。
- **Output (`flat-output`)**: 外部 `ffmpeg` プロセスとのパイプ連携による MP4 録画（libx264 + aac）と RTMP/RTMPS 配信（URL バリデーション）、直近 N 秒の `HighlightRingBuffer` から横型／縦型 9:16 ショート動画を即時書き出し。

## Licensing

Licensed under either of Apache License, Version 2.0 (`LICENSE-APACHE`) or MIT license (`LICENSE-MIT`) at your option.

FFmpeg is **not linked** into this project. `flat-output` and `flat-capture` invoke an external `ffmpeg` binary over pipes, keeping the core permissively licensed while allowing users to bring their own FFmpeg builds and hardware encoders.

## Requirements

- Rust 1.85+ (edition 2021)
- `ffmpeg` / `ffprobe` on `PATH` for real capture, MP4 recording, RTMP streaming and highlight export (the engine itself builds and unit tests virtual sources without FFmpeg installed).

## Build & Test

```bash
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

## Workspace Layout

```
crates/
  flat-core/     Scene model, Magic Move interpolation, snapping, presets, JSON persistence
  flat-render/   SoftwareRenderer, text/font, effects, PNG/JPEG encoding
  flat-capture/  VideoSource trait, virtual sources, FFmpegCaptureSource
  flat-audio/    3-Bus audio mixer, DSP chain, meters, virtual/ffmpeg sources
  flat-output/   FFmpeg MP4 recorder, RTMP streamer, HighlightRingBuffer, OutputStats
```

## Design Notes

- No native audio C libraries (`alsa-sys`, `cpal`, etc.) are required. Audio capture goes through virtual generators or the external FFmpeg subprocess.
- `src-tauri/` and the React frontend are intentionally not part of this phase; only the Rust core engine and OSS files are included.
- See `docs/implementation-plan.md` for the full roadmap (Phase 1-5).
