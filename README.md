# flat-stream

OBS Studio の複雑なシーン／ソース／フィルタ階層を排し、**Flat Scene Graph + Magic Move + 3-Bus Audio Matrix + Dual-Canvas Compositor** を単一の Rust コアエンジンとして統合した次世代フラット配信スタジオ。

## 特徴

- **Flat Scene Graph (`flat-core`)**: フラットなレイヤー配列 + `z_index` + プリセット 3 種（GameStream / TalkCamera / TechPresentation）。10種のソース（画面/ウィンドウ/カメラ/画像/テキスト/メディア/ブラウザ/コメント/字幕/目隠し）と JSON 保存・復元に対応。
- **Magic Move & Studio Mode**: 同一 `layer_id` の Transform を Linear / EaseInOut / Spring で補間。Preview / Program 2画面スタジオモード（Magic Move 送出・0ms カット）を搭載。
- **Software Renderer (`flat-render`)**: Pure Rust の RGBA8888 高速ソフトウェアレンダラー。16:9 / 9:16 デュアルレンダリング、クロマキー・色補正・シャープネス・映像フィルタ、角丸、ドロップシャドウ、ぼかし、PNG/JPEG プレビュー出力。
- **Capture (`flat-capture`)**: `VideoSource` trait + 仮想ソース + 外部 `ffmpeg` による画面/ウィンドウ/カメラ/メディアキャプチャおよび実デバイス列挙。
- **Audio (`flat-audio`)**: Monitor / Stream / Record の 3-Bus 独立ルーティングミキサー、DSP プリセット、同期オフセット遅延、L/R バランス、モノラルダウンミックス、3バンド biquad EQ、ノイズゲート、コンプレッサー、ソフトリミッター、RMS/Peak メーター。
- **Output (`flat-output`)**: 外部 `ffmpeg` パイプ連携によるハードウェアエンコーダ自動検出（NVENC / VideoToolbox / QSV / AMF / VAAPI / x264）、MP4/MKV/WebM/FLV 録画（一時停止・再開対応）、RTMP/RTMPS/SRT 配信、独立リプレイバッファとショート動画即時書き出し。
- **Desktop Studio UI (`src-tauri/` & `src/`)**: Tauri v2 + React 19 + Zustand によるデスクトップアプリ。ワンオペコックピット（YouTube/Twitch チャット・ローカル Whisper 字幕）、Undo/Redo、カスタムホットキー、シーンコレクション、OBS 風ステータスバーを統合。

## Licensing

Licensed under either of Apache License, Version 2.0 (`LICENSE-APACHE`) or MIT license (`LICENSE-MIT`) at your option.

FFmpeg is **not linked** into this project. `flat-output` and `flat-capture` invoke an external `ffmpeg` binary over pipes, keeping the core permissively licensed while allowing users to bring their own FFmpeg builds and hardware encoders.

## Requirements

- Rust 1.85+ (edition 2021)
- `ffmpeg` / `ffprobe` on `PATH` for real capture, MP4 recording, RTMP streaming and highlight export (the engine itself builds and unit tests virtual sources without FFmpeg installed).

## Build & Test

```bash
# Rust core & Tauri backend
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings

# Frontend & Desktop app
pnpm typecheck
pnpm test
pnpm build
pnpm tauri dev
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
- See `docs/implementation-plan.md` for the full roadmap (Phase 1-5).
