# flat-stream

OBS Studio の複雑なシーン／ソース／フィルタ階層を排し、**Flat Scene Graph + Magic Move + 3-Bus Audio Matrix + Dual-Canvas Compositor** を単一の Rust コアエンジンとして統合した次世代フラット配信スタジオ。

## 特徴

- **Flat Scene Graph (`flat-core`)**: フラットなレイヤー配列 + `z_index` + プリセット 3 種（GameStream / TalkCamera / TechPresentation）。11種のソース（画面/ウィンドウ/カメラ/ゲスト/画像/テキスト/メディア/ブラウザ/コメント/字幕/目隠し）と JSON 保存・復元に対応。
- **Magic Move & Studio Mode**: 同一 `layer_id` の Transform を Linear / EaseInOut / Spring で補間。Preview / Program 2画面スタジオモード（Magic Move 送出・0ms カット）を搭載。
- **Software Renderer (`flat-render`)**: Pure Rust の RGBA8888 高速ソフトウェアレンダラー。16:9 / 9:16 デュアルレンダリング、クロマキー・色補正・シャープネス・映像フィルタ、角丸、ドロップシャドウ、ぼかし、PNG/JPEG プレビュー出力。
- **Capture (`flat-capture`)**: `VideoSource` trait + 仮想ソース + 外部 `ffmpeg` による画面/ウィンドウ/カメラ/メディアキャプチャおよび実デバイス列挙。
- **Audio (`flat-audio`)**: Monitor / Stream / Record の 3-Bus 独立ルーティングミキサー、DSP プリセット、同期オフセット遅延、L/R バランス、モノラルダウンミックス、3バンド biquad EQ、ノイズゲート、コンプレッサー、ソフトリミッター、RMS/Peak メーター。
- **Output (`flat-output`)**: 外部 `ffmpeg` パイプ連携によるハードウェアエンコーダ自動検出（NVENC / VideoToolbox / QSV / AMF / VAAPI / x264）、MP4/MKV/WebM/FLV 録画（一時停止・再開対応）、RTMP/RTMPS/SRT 配信、独立リプレイバッファとショート動画即時書き出し。
- **Desktop Studio UI (`src-tauri/` & `src/`)**: Tauri v2 + React 19 + Zustand によるデスクトップアプリ。ワンオペコックピット（YouTube/Twitch チャット・ローカル Whisper 字幕）、Undo/Redo、カスタムホットキー、シーンコレクション、OBS 風ステータスバーを統合。

## URL コラボ（WebRTC）

1. 配信者は「コックピット」→「URL コラボ」→「ゲストを招待」でレイヤーを追加します。ブラウザ版は現在のページから招待 URL を作ります。デスクトップ版の初回や別端末から localhost にアクセスできない場合は、`pnpm build` の `dist/` を配信する HTTPS ページを「参加ページの設定」で指定してください。設定はこの端末で次の招待にも使います。
2. 配信者は「Offer 作成」を押し、招待 URL と Offer 全文をゲスト本人に個別に送ります。接続情報にはネットワーク情報が含まれるため、公開チャットには貼り付けないでください。
3. ゲストはリンクを開き、Offer を貼り付け、カメラとマイクを許可して Answer を配信者に返します。配信者が「Answer を適用」を押すと接続を開始します。
4. 終了時は「切断」を押します。再接続には新しい Offer と Answer が必要です。プロジェクトには招待設定を保存し、SDP や映像は保存しません。

外部のシグナリング、STUN、TURN サーバーは使用しません。直接通信できないネットワークでは接続できません。デスクトップ版ではゲスト映像を最大約 15 fps、640×360 で Rust に渡します。ゲスト音声はモニター再生用で、録画・配信用の音声バスには入りません。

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
