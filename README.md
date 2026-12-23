# flat-stream

OBS Studio の複雑なシーン／ソース／フィルタ階層を排し、**Flat Scene Graph + Magic Move + 3-Bus Audio Matrix + Dual-Canvas Compositor** を単一の Rust コアエンジンとして統合した次世代フラット配信スタジオ。

## 特徴

- **Flat Scene Graph (`flat-core`)**: フラットなレイヤー配列 + `z_index` + プリセット 3 種（GameStream / TalkCamera / TechPresentation）。11種のソース（画面/ウィンドウ/カメラ/ゲスト/画像/テキスト/メディア/ブラウザ/コメント/字幕/目隠し）と JSON 保存・復元に対応。
- **Magic Move & Studio Mode**: 同一 `layer_id` の Transform を Linear / EaseInOut / Spring で補間。Preview / Program 2画面スタジオモード（Magic Move 送出・0ms カット）を搭載。
- **GPU Compositor (`flat-render`)**: `wgpu`（Vulkan / Metal / DX12）による WGSL シェーダ合成（16:9 / 9:16 デュアル合成・角丸・クロマキー・色補正・ガウスぼかし・Smart Zoom）と `SoftwareRenderer` 自動フォールバック。
- **Native Capture (`flat-capture`)**: OS ネイティブ低遅延キャプチャ（Windows WGC / Linux PipeWire + Portal / macOS ScreenCaptureKit）＋外部 `ffmpeg` 自動フォールバックおよび仮想ソース。
- **Audio & AI Denoise (`flat-audio`)**: Monitor / Stream / Record の 3-Bus + 6トラック録画ミキサー、アプリ別ネイティブ音声分離（WASAPI Process Loopback / PipeWire）、RNNoise ベースの AI ノイズ抑制、3バンド EQ・ダイナミクス・サウンドボード。
- **Output & Virtual Camera (`flat-output`)**: Multi-RTMP 同時マルチ配信（11プラットフォーム対応）、ハードウェアエンコーダ自動検出、MP4/MKV/WebM/FLV 録画、独立リプレイ・字幕付き 9:16 ショート書き出し、3 OS 仮想カメラ（Win/macOS/Linux）。
- **Desktop Studio UI (`src-tauri/` & `src/`)**: Tauri v2 + React 19 + Zustand。ワンオペコックピット（チャット・ローカル Whisper 字幕＆多言語翻訳・演出マクロ・Privacy Guard）、URL コラボ、OBS シーン JSON インポート、配信前診断、OBS-WS v5、自動アップデーター。

## 背景透過とテクスチャ共有（F2）

インスペクタの「フィルタ」で「背景透過」を追加すると、透過・ぼかし・単色から選べます。内蔵の簡易推定は上端と左右端の色を背景の目安にします。背景が単色に近い場所で使い、配信前にプレビューで確認してください。人物認識や機密情報の保護には使えません。隠したい領域には「目隠し」を使用してください。

**保存時の互換性**　背景透過を含むプロジェクトは 0.4.0 以前のバイナリでは開けません。以前の版と併用する場合は、追加前のファイルも残してください。

Windows の Spout2 と macOS の Syphon は実機検証前のため、既定では無効です。デスクトップ版の起動時に環境変数 `FLAT_STREAM_TEXTURE_SHARE=on` を指定すると有効になります。`off` で無効に戻せます。macOS ではアプリバンドルの `Contents/Frameworks/` または `/Library/Frameworks/` に Metal 対応の `Syphon.framework` が必要です。

- 受信するには「画面」レイヤーの「ソース」で送信者を選びます。表示されない場合は「再検出」を押してください。
- 送信するには「設定」→「外部連携」→「テクスチャ共有」で送信者名を指定し、上部の Spout または Syphon をオンにします。名前は端末に保存されます。共有されるのは目隠しなどを合成した番組映像です。
- 送受信とも映像は不透明です。ブラウザ版の「共有 デモ」は外部アプリに送信しません。

## URL コラボ（WebRTC）

1. 配信者は「コックピット」→「URL コラボ」→「ゲストを招待」でレイヤーを追加します。ブラウザ版は現在のページから招待 URL を作ります。デスクトップ版の初回や別端末から localhost にアクセスできない場合は、`pnpm build` の `dist/` を配信する HTTPS ページを「参加ページの設定」で指定してください。設定はこの端末で次の招待にも使います。
2. **自動接続（デスクトップ版）**では「シグナリング起動 / ルーム作成」を押し、「招待 URL(トークン付き)」をコピーしてゲスト本人に送ります。ゲストはリンクを開き「カメラとマイクを有効にして参加」を押します。ルームは作成から 10 分で失効します。再作成した場合は新しいリンクを送ってください。
3. **手動接続**では「Offer 作成」を押し、通常の招待 URL と Offer 全文をゲストに送ります。ゲストは Offer を貼り付け、カメラとマイクを許可して Answer を返します。配信者が「Answer を適用」を押すと接続を開始します。自動接続に失敗したときは「手動で接続」からも入力できます。
4. 同時接続は 4 人までです。終了時は対象のゲストの「切断」を押します。招待リンクや接続情報は公開チャットに貼らないでください。トークンは URL のフラグメントに入り、参加ページを開くと履歴から取り除かれます。プロジェクトにはトークン、SDP、ゲストの音声・映像、ミックス設定を保存しません。

### スマホを無線カメラとして使う

同じ LAN 内でも、自動接続には **HTTPS の参加ページと HTTPS のシグナリング公開先の両方** が必要です。内蔵サーバーはループバック専用です。STUN / TURN を設定しても、スマホから内蔵サーバーに直接アクセスできません。

1. 「参加ページの設定」で公開ページを指定します。「外部リレー URL(任意)」に入れる公開先は内蔵サーバーの状態で変わります。
   - **起動前**は互換リレーの HTTPS URL を指定します。最初の認証付き Offer でルームを作成し、トークンを照合して Offer と Answer を交換するリレーが必要です。
   - **起動済み**なら、内蔵サーバーへ転送する HTTPS トンネルまたは TLS プロキシの公開 URL を指定します。
2. 画質を選び「スマホカメラとして招待」をオンにして、ルームを作成します。「QR コードを表示」でスマホから読み取るか、トークン付きリンクを送ります。QR は端末内で生成します。トークンを含むため配信画面には映さないでください。
3. スマホで必要な場合だけ「マイクも使う」を選び、「カメラを開始」を押して権限を許可します。背面優先で開始し、前面カメラに切り替えるとプレビューだけが左右反転します。終了時は「切断」を押してください。

### STUN / TURN 設定と認証情報

直接接続が難しい場合は「STUN / TURN 設定」で接続候補を探す STUN や映像・音声を中継する TURN を指定し、「設定を適用」を押します。サーバーは別途用意してください。例は `stun:stun.example.com:3478`、`turns:turn.example.com:5349?transport=tcp` です。TURN にはユーザー名とパスワードが必要です。設定は全ルーム共通で、アプリのメモリだけに保持します。再起動後は再入力してください。

- 内蔵サーバーでは、トークン認証済みのゲストが Offer と一緒に ICE 設定を取得します。Answer を受理するとルームから設定を削除します。HTTPS トンネルの運営者は SDP、トークン、ICE 設定を読める場合があります。
- 外部リレーでは既定で配信者側だけに適用します。ゲスト側で UDP が遮断されている場合などは接続できないことがあります。「このリレーに STUN / TURN の認証情報を預ける」に同意すると、Offer 本文に `iceServers` を含めます。認証済みゲストだけにこの情報を返す信頼できるリレーを使ってください。手動接続では配信者側だけに適用します。
- **期限付きの TURN 認証情報を推奨します。** 認証済みゲストに渡した情報はルーム終了後も取り消せません。「設定を消去」は参照を削除します。メモリのゼロ消去は保証しません。

### 映像と音声

| 画質 | デスクトップ版の出力用映像 | 最大フレームレートの目安 | 送信ビットレート上限 |
| --- | --- | --- | --- |
| 標準（既定） | 640×360 | 約 15 fps | ブラウザに任せる |
| HD | 1280×720 | 約 30 fps | 4 Mbps |
| フル HD | 1920×1080 | 約 30 fps | 8 Mbps |

画質とカメラモードの変更は次の接続から反映されます。取得画質とビットレート制御はブラウザや端末に依存します。処理が追いつかないときはフレームを間引きます。

ゲストごとに音量、Monitor（試聴）、Stream（配信）、Archive（録画）、録画トラックを設定できます。試聴は動画要素で再生します。デスクトップ音声を配信に含める場合は二重音声を防ぐため Monitor をオフにしてください。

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
