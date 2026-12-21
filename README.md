# flat-stream

OBS Studio の複雑なシーン／ソース／フィルタ階層を排し、**Flat Scene Graph + Magic Move + 3-Bus Audio Matrix + Dual-Canvas Compositor** を単一の Rust コアエンジンとして統合した次世代フラット配信スタジオ。

## 特徴

- **Flat Scene Graph (`flat-core`)**: フラットなレイヤー配列 + `z_index` + プリセット 3 種（GameStream / TalkCamera / TechPresentation）。11種のソース（画面/ウィンドウ/カメラ/ゲスト/画像/テキスト/メディア/ブラウザ/コメント/字幕/目隠し）と JSON 保存・復元に対応。
- **Magic Move & Studio Mode**: 同一 `layer_id` の Transform を Linear / EaseInOut / Spring で補間。Preview / Program 2画面スタジオモード（Magic Move 送出・0ms カット）を搭載。
- **GPU Compositor (`flat-render`)**: `wgpu`（Vulkan / Metal / DX12）による WGSL シェーダ合成（16:9 / 9:16 デュアル合成・角丸・クロマキー・色補正・ガウスぼかし・Smart Zoom）と `SoftwareRenderer` 自動フォールバック。
- **Native Capture (`flat-capture`)**: OS ネイティブ低遅延キャプチャ（Windows WGC / Linux PipeWire + Portal / macOS ScreenCaptureKit）＋外部 `ffmpeg` 自動フォールバックおよび仮想ソース。
- **Audio & AI Denoise (`flat-audio`)**: Monitor / Stream / Record の 3-Bus + 6トラック録画ミキサー、アプリ別ネイティブ音声分離（WASAPI Process Loopback / PipeWire）、RNNoise ベースの AI ノイズ抑制、3バンド EQ・ダイナミクス・サウンドボード。
- **Output & Virtual Camera (`flat-output`)**: Multi-RTMP 同時マルチ配信（11プラットフォーム対応）、ハードウェアエンコーダ自動検出、MP4/MKV/WebM/FLV 録画、独立リプレイ・字幕付き 9:16 ショート書き出し、3 OS 仮想カメラ（Win/macOS/Linux）。
- **Desktop Studio UI (`src-tauri/` & `src/`)**: Tauri v2 + React 19 + Zustand。ワンオペコックピット（チャット・ローカル Whisper 字幕＆多言語翻訳・演出マクロ・Privacy Guard）、URL コラボ v2、OBS シーン JSON インポート、配信前診断、OBS-WS v5、自動アップデーター。

## URL コラボ（WebRTC）

1. 配信者は「コックピット」→「URL コラボ」→「ゲストを招待」でレイヤーを追加します。ブラウザ版は現在のページから招待 URL を作ります。デスクトップ版の初回や別端末から localhost にアクセスできない場合は、`pnpm build` の `dist/` を配信する HTTPS ページを「参加ページの設定」で指定してください。設定はこの端末で次の招待にも使います。
2. **自動接続（デスクトップ版）**では「シグナリング起動 / ルーム作成」を押し、「招待 URL(トークン付き)」をコピーしてゲスト本人に送ります。ゲストはリンクを開き「カメラとマイクを有効にして参加」を押します。ルームは作成から 10 分で失効します。再作成した場合は新しいリンクを送ってください。
3. **手動接続**では「Offer 作成」を押し、通常の招待 URL と Offer 全文をゲストに送ります。ゲストは Offer を貼り付け、カメラとマイクを許可して Answer を返します。配信者が「Answer を適用」を押すと接続を開始します。自動接続に失敗したときは「手動で接続」からも入力できます。
4. 同時接続は 4 人までです。終了時は対象のゲストの「切断」を押します。招待リンクや接続情報は公開チャットに貼らないでください。トークンは URL のフラグメントに入り、参加ページを開くと履歴から取り除かれます。プロジェクトにはトークン、SDP、ゲストの音声・映像、ミックス設定を保存しません。

内蔵サーバーはループバック専用です。公開参加ページを用意しても、別端末から内蔵サーバーには直接接続できません。別端末で自動接続する場合は、内蔵サーバーの起動前に互換リレーの HTTPS URL を指定してください。リレー側で最初の認証付き Offer を受け付けてルームを作成する必要があります。内蔵サーバーが起動済みの場合、入力した URL は内蔵サーバーへ転送する HTTPS トンネルや TLS プロキシの公開先として扱います。リレーは接続情報の交換専用です。STUN / TURN は使用しないため、直接通信できないネットワークでは接続できません。

デスクトップ版ではゲスト映像を最大約 15 fps、640×360 で Rust に渡します。ゲストごとに音量、Monitor（試聴）、Stream（配信）、Archive（録画）、録画トラックを設定できます。試聴は動画要素で再生します。デスクトップ音声を配信に含める場合は二重音声を防ぐため Monitor をオフにしてください。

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
  flat-render/   wgpu GPU compositor (WGSL shaders), SoftwareRenderer fallback, effects, text/font
  flat-capture/  OS-native capture (WGC/PipeWire/SCK), FFmpeg fallback, virtual sources
  flat-audio/    3-Bus audio mixer, per-app native capture (WASAPI/PipeWire), AI denoise, soundboard
  flat-output/   Multi-RTMP, MP4/MKV/WebM recorder, subtitled 9:16 highlights, 3-OS virtual camera
```

## Design Notes

- No native audio C libraries (`alsa-sys`, `cpal`, etc.) are required. Audio capture goes through virtual generators or the external FFmpeg subprocess.
- See `docs/implementation-plan.md` for the full roadmap (Phase 1-5).
