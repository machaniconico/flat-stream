# Plan 5 — Native Extensions Roadmap (`flat-stream` 次期フェーズ設計書)

Gap 1〜4（OBS WebSocket v5 Pro 拡張・マルチビュー・スティンガートランジション・配信ヘルス監視＆匿名診断エクスポート）の完了により、`flat-stream` は配信スイッチャー・演出・外部連携・運用監視の中核領域で OBS Studio 相当の機能水準に到達しました。

本書は、OBS との残る **OS／ネイティブ拡張領域 3 テーマ**（Game Capture フック、VST プラグインホスト、SRT/WHIP 低遅延プロトコル）を、`flat-stream` の既存クレート構成・ライセンス境界・セキュリティ不変条件を壊さずに段階実装するためのアーキテクチャおよびフェーズ計画です。

---

## 0. 全体方針・不変条件・推奨実装順

### 既存不変条件（全トラック共通）
1. **永続フォーマット後方互換**: `crates/flat-core/src/model.rs` への新フィールド追加は必ず `#[serde(default, skip_serializing_if = ...)]` と TS `src/lib/projectJson.ts` のスパース出力を揃え、`src/test/fixtures/rust-core.json` の SHA-256 を不変に保つ。
2. **依存クレート・ライセンス規律**: `src-tauri/Cargo.toml` のランタイム依存 allowlist（`src/test/updater.test.tsx` で検証）を無断拡張しない。GPLv3 系 SDK やネイティブ DLL は **別プロセス（サイドカー）または明示的オプトイン機能フラグ** に分離し、本体ライセンスとクラッシュ耐性を守る。
3. **秘匿リダクション**: SRT `passphrase` / `streamid`、WHIP `Authorization: Bearer` トークン、プラグイン例外ログ内のユーザーパス等は、Gap 4 で整備した `flat_core::privacy` と `src-tauri/src/diagnostics.rs`（fail-closed）へ必ず統合する。
4. **リスク等級**: 3 トラックすべて外部プロセス・ネイティブ ABI・ネットワーク認証・永続スキーマに関わるため **R3**（S6 SPEC → S7 独立テストロック → S8 実装 → S9 二重レビュー → S10 ブラインド判定）で進める。

### 推奨着手順（ROI × リスク順）

```mermaid
flowchart LR
  C1["Phase 5C-1: SRT (FFmpeg libsrt)"] --> C2["Phase 5C-2: WHIP (WebRTC Ingest)"]
  C2 --> B1["Phase 5B: Out-of-Process VST3/CLAP Host"]
  B1 --> A1["Phase 5A: DX11/12 & Vulkan Game Capture"]
```

| 優先順 | トラック | 既存資産との親和性 | 主なボトルネック |
| :---: | :--- | :--- | :--- |
| **1** | **Track C-1: SRT** | 極高（`flat-output/ffmpeg.rs` + `privacy.rs` + `diagnostics.rs` が既に `srt://` を認識） | FFmpeg バイナリの `libsrt` 有無検出 |
| **2** | **Track C-2: WHIP** | 高（`StreamTargetStatus` / `BitrateAdapter` / `StreamHealthModal` を再利用可能） | WebRTC スタック選定（`str0m` 等）と Cargo allowlist 審査 |
| **3** | **Track B: VST3/CLAP** | 中（`flat-audio/src/dsp.rs`・`mixer.rs` のチェーンへ挿入） | 別プロセス化 IPC・ライセンス境界・ネイティブ GUI ウィンドウ |
| **4** | **Track A: Game Capture** | 中（`flat-capture/src/texture_share/` の共有テクスチャ受信基盤を再利用可能） | EV コード署名・アンチチート許可リスト（EAC / BattlEye / Vanguard） |

---

## 1. Track C — SRT / WHIP 低遅延配信プロトコル

### 現状の土台
- `crates/flat-output/src/rtmp.rs`・`ffmpeg.rs`・`bitrate_adapt.rs`
- `src-tauri/src/multistream.rs`（`StreamTargetRequest`, `ReconnectPolicy`, `StreamResilience`）
- `crates/flat-core/src/privacy.rs`（`srt://` のシークレットリダクション既実装）
- `src-tauri/src/diagnostics.rs`（`srt://[REDACTED]` 検証・fail-closed 既実装）

### Phase 5C-1: SRT (`srt://`) ネイティブ対応（最小差分・依存追加ゼロ）
- **トランスポート**: `flat-output` の FFmpeg 出力経路を拡張し、`srt://` URL に対して `-f mpegts`・`mode=caller`・`latency=<ms>`・`pkt_size=1316`・`transtype=live` を安全に組み立てる。
- **能力検出**: `SystemCapabilities` に `srt_available: bool`（`ffmpeg -protocols` で `srt` を検出）を追加し、未対応 FFmpeg 環境では UI で明確に案内する。
- **セキュリティ**: `passphrase` や `streamid` は `StreamTargetRequest` の秘匿フィールドとして扱い、CLI 引数ログ・エラー文・診断バンドルから完全除去する（Gap 4 の `Secrets` 検査を拡張）。
- **ヘルス統合**: SRT 送信時のドロップ・再接続・実測ビットレートを既存の `StreamTargetStatus` と `StreamHealthModal` へそのまま流す。

### Phase 5C-2: WHIP (RFC 9725) WebRTC-HTTP Ingestion
- **シグナリング**: `POST <whip_endpoint>`（`Content-Type: application/sdp` + `Authorization: Bearer <token>`）で SDP Offer を送信し、`201 Created` の SDP Answer と `Location`（リソース削除用 `DELETE` エンドポイント）を保持する。
- **メディア送信**: 新規サブクレート `crates/flat-whip`（オプトイン機能または別バイナリ）で ICE / DTLS / SRTP（H.264 / AV1 + Opus）を送出。`StreamEncoder` トレイト（`src-tauri/src/multistream.rs`）を実装することで、既存のマルチ配信・自動再接続・`StreamHealthModal` とシームレスに統合する。
- **テレメトリ**: RTCP Receiver Report から `rtt_ms`・`packet_loss_pct`・`network_dropped_frames` を直接取得し、Gap 4 のドロップ内訳精度をさらに向上させる。
- **セキュリティ**: `Bearer` トークンおよび `Location` URL 内のセッショントークンは `flat_core::privacy` で必須リダクション対象とする。

---

## 2. Track B — VST2 / VST3（＋CLAP）オーディオプラグインホスト

### 現状の土台
- `crates/flat-audio/src/dsp.rs`（内蔵 EQ・コンプレッサー・ノイズゲート）
- `crates/flat-audio/src/denoise.rs`（RNNoise）
- `crates/flat-audio/src/mixer.rs`（Monitor / Stream / Record 3 バス）

### アーキテクチャ原則：Out-of-Process プラグインホスト
サードパーティ VST プラグインはクラッシュ・メモリ破壊・リアルタイムスレッドでのロック頻発が避けられません。`flat-stream` 本体の配信停止を防ぐため、**必ず別プロセス（`flat-vst-host` サイドカー）** でプラグインを読み込みます。

```mermaid
flowchart LR
  M["flat-audio Mixer (RT Thread)"] -- "Lock-Free SHM Ring (PCM f32)" --> H["flat-vst-host (Sidecar Process)"]
  H -- "Processed PCM f32" --> M
  UI["React Audio Filter UI"] -- "JSON-RPC / Named Pipe (Param / Preset / Editor)" --> H
```

- **タイムアウト・クラッシュ時のフェイルセーフ**: 1 オーディオブロック（例: 10ms / 480 samples）以内に `flat-vst-host` から応答がない場合、ミキサーは該当プラグインを **自動バイパス（ドライ音通過）** して音切れを防ぎ、UI に「プラグイン応答停止（バイパス中）」を表示してバックグラウンド再起動を試みる。
- **ライセンス戦略**:
  - **第 1 優先: CLAP (MIT)** ＋ **VST3**（Steinberg VST3 SDK のライセンス条件に従い、独立ビルド可能なサイドカー境界で分離）。
  - **VST2**: Steinberg により SDK 配布終了済みのため、既存ユーザーのレガシー互換用としてクリーンルーム ABI シムのみ別プラグインローダーで任意対応。
- **データモデル（`flat-core`）**: オーディオソースごとの `plugin_chain: Vec<AudioPluginSlot>`（`#[serde(default, skip_serializing_if = "Vec::is_empty")]`）に、`plugin_id`・`format`（`vst3` / `clap` / `vst2`）・`enabled`・`bypass_on_error`・`state_b64`（サイズ上限・サニタイズ付き）を保存。

### フェーズ分割
- **Phase 5B-1**: `flat-vst-host` プロセスプロトコル（共有メモリ PCM リング + 制御パイプ）、バイパス＆自動復旧、モックプラグインによるヘッドレス受け入れテスト。
- **Phase 5B-2**: OS 標準パス（Windows `Common Files\VST3`, macOS `/Library/Audio/Plug-Ins/VST3`, Linux `~/.vst3`）のスキャン・一覧キャッシュ・DSP チェーン接続。
- **Phase 5B-3**: ネイティブエディタウィンドウ埋め込み／フローティング表示とパラメータ永続化 UI。

---

## 3. Track A — Game Capture (DirectX 11/12 & Vulkan Hook)

### 現状の土台
- `crates/flat-capture/src/native_win.rs`（Windows Graphics Capture / WGC）
- `crates/flat-capture/src/texture_share/`（Windows DXGI 共有ハンドル・macOS IOSurface・共有メモリ受信基盤が **既に実装済み**！）

### なぜフックが必要か・どこで WGC にフォールバックするか
- 現行の WGC（`native_win.rs`）は境界線なしウィンドウ（Borderless）や通常ウィンドウで安全かつ高速に動作する一方、**排他フルスクリーン（Exclusive Fullscreen）** や **アンチチート非干渉下での超低遅延ゼロコピー取得** では DirectX / Vulkan の `Present` フックが必要になる。
- ただし、**BattlEye / Easy Anti-Cheat / Riot Vanguard 等のカーネルアンチチートは未署名 DLL のインジェクションをブロック（最悪アカウント警告）** する。したがって以下を絶対原則とする：
  1. フック DLL は **EV コード署名証明書** での署名＋主要アンチチートベンダーへのホワイトリスト申請が完了するまで、既定では **WGC 自動フォールバック** を維持する。
  2. UI に「ゲームキャプチャ（自動：フック失敗時は WGC へ安全フォールバック）」を明示する。

### アーキテクチャ
1. **送信側（インジェクト DLL / Vulkan レイヤー）**:
   - **DX11 / DX12**: `IDXGISwapChain::Present` / `Present1` をフックし、バックバッファを `D3D11_RESOURCE_MISC_SHARED_NTHANDLE`（DX12 は `ID3D12Device::CreateSharedHandle`）共有テクスチャへ GPU 側コピー（CPU リードバックなし）。
   - **Vulkan**: 暗黙的 Vulkan レイヤー（`VK_LAYER_FLAT_STREAM_capture`、レジストリ登録）で `vkQueuePresentKHR` をインターセプトし、`VK_KHR_external_memory_win32` 経由で DXGI 共有ハンドルへ出力。
2. **受信側（既存 `flat-capture/src/texture_share/` 拡張）**:
   - 共有メモリヘッダ（解像度・フォーマット・フレーム番号・`HANDLE`）を受け取り、既存の `flat-render`（`wgpu` バックエンド）へゼロコピー取り込み。
3. **プロセス管理・権限分離**:
   - 32-bit / 64-bit それぞれの軽量ヘルパー（`flat-capture-helper-x64.exe` / `x86.exe`）で対象プロセスへのフックを管理し、メインアプリ権限を昇格させない。

### フェーズ分割
- **Phase 5A-1**: DX11 共有テクスチャ送信ヘルパー＋`flat-capture/src/texture_share/` 統合＋合成テストアプリでの E2E 検証（署名不要のローカル検証）。
- **Phase 5A-2**: DX12 (`ID3D12CommandQueue` 共有) ＋ Vulkan 暗黙的レイヤー対応、HDR→SDR トーンマップ整合。
- **Phase 5A-3**: EV コード署名パイプライン（GitHub Actions Windows ビルド連携）、WGC 自動フォールバック、アンチチート互換性リスト整備。

---

## 4. 次期フェーズ開始前の確認事項

1. **最初の着手トラック**: 最小リスクで即効性の高い **Phase 5C-1（SRT 対応）** から着手するのが最適です。
2. **配布・署名要件**: Track A（Game Capture）および Track B（VST3）を一般配布する場合は、Windows EV コード署名証明書および Steinberg VST3 ライセンス条件の確認が前提となります。
3. **現行ブランチの取り扱い**: Gap 1〜4 の 4 コミット（`fdab91b`, `9387e0e`, `aa802bf`, `39fcba7`）はすべてローカル `main` に検証済み・コミット済みです（未プッシュ）。
