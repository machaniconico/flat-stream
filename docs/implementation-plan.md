# `flat-stream` 実装計画書 — OBS を超える次世代フラット配信スタジオ

## Goal Description

`flat-stream` は、OBS Studio の歴史的負債（C/Qt/libobs ベースの複雑な階層構造、外部ツール継ぎ接ぎ前提の運用、オーディオ設定の難解さ）から脱却し、**あらゆる配信者（ゲーム・雑談・VTuber・解説・コラボ）が起動から数分でプロ品質の配信を始められるクロスプラットフォーム配信ソフト**を構築するプロジェクトです。

本計画では、合意した **6つの差別化要素** を後付けプラグインではなく、**単一のフラットなコアアーキテクチャ（Rust + GPU合成 + Tauri v2）** として一貫設計し、Phase 1（MVP）から Phase 5 まで段階的に実装するロードマップと、Phase 1 の具体的設計を定義します。

---

## Confirmed Decisions & Licensing Strategy

> [!IMPORTANT]
> **最終承認のお願い**
> ご回答内容を反映して技術スタック・ライセンス境界・優先ロードマップを確定しました。内容に問題なければ、**Phase 1（MVP）の実装開始**をご指示ください。

- **技術スタック**: Rust (Cargo Workspace) + **Tauri v2** + **React 19 + TypeScript + Vite + Tailwind CSS + Zustand**
- **OSS 公開ライセンス（推奨: `Apache-2.0 OR MIT`）**:
  - **FFmpeg とのライセンス分離**: `libx264` 等の GPL エンコーダを静的リンクすると本体も GPL 化するため、`flat-output` は **外部 `ffmpeg` バイナリとの高速パイプ/IPC連携（サブプロセス方式）** を標準採用します。これにより本体を permissive ライセンス（MIT/Apache-2.0）で公開でき、ユーザーのシステム FFmpeg やハードウェアエンコーダ（NVENC / AMF / QSV / VideoToolbox / VAAPI）も柔軟に利用できます。
  - **AI モデル（Phase 4）**: Whisper 等の重みファイルはリポジトリに同梱せず、アプリ内から公式配布先へオンデマンドダウンロードする設計にします。
- **優先機能ロードマップ**:
  1. **Phase 1 (MVP)**: Flat キャンバス＋Magic Move 遷移＋基本 3-Bus Audio マトリクス＋ローカル録画/RTMP 配信の縦貫パイプライン
  2. **Phase 2（最優先拡張）**: **ワンオペコックピット**（YouTube/Twitch コメント統合・ピン留め・即時切り抜き）＋**アプリ別音声完全分離**（OS ネイティブ API + AI ノイズ除去）
  3. **Phase 3**: **横・縦同時配信**（16:9 + 9:16 デュアル GPU 合成）＋ URL コラボ（WebRTC ゲストソース）
  4. **Phase 4**: **AI 字幕**（ローカル Whisper リアルタイム文字起こし・翻訳オーバーレイ）＋自動ハイライト検知
  5. **Phase 5**: エンジニア・解説特化（通知・秘密情報の自動ぼかし、自動ズーム＆パン、キーストローク表示）

---

## Architecture Overview

OBS が「シーン／ソース／フィルタ／ミキサー／外部プラグイン」と分断されているのに対し、`flat-stream` は **「Flat Scene Graph（宣言的レイアウト）」「3-Bus Audio Matrix」「Dual-Canvas GPU Compositor」** の3本柱で全6差別化要素を自然に収容します。

```mermaid
flowchart TB
    subgraph UI["UI Layer (Tauri v2 WebView / TypeScript)"]
        Canvas["Flat Canvas Editor\n(Figmaライク操作・スナップ・プリセット)"]
        Cockpit["One-Op Cockpit\n(コメント統合・ピン留め・ハイライト印)"]
        AudioUI["3-Bus Audio Matrix UI\n(自分 / 配信 / 録画 × ワンノブDSP)"]
    end

    subgraph IPC["Tauri IPC + Shared Texture / Frame Stream"]
        Cmd["Commands & State Sync (JSON/Binary)"]
        Preview["Low-Latency Preview Stream"]
    end

    subgraph Core["Rust Core Engine (Cargo Workspace)"]
        Scene["flat-core\nFlat Scene Graph & Magic Move 補間"]
        Capture["flat-capture\n画面/ウィンドウ/カメラ/WebRTCゲスト"]
        Render["flat-render (wgpu)\n16:9 & 9:16 同時GPU合成・ぼかし・ズーム"]
        Audio["flat-audio (cpal)\nアプリ別音声分離・3バス混合・AIノイキャン"]
        Output["flat-output (FFmpeg)\nRTMP/SRT配信・録画・即時クリップバッファ"]
        AI["flat-ai (Sidecar/ONNX)\nローカル字幕・盛り上がり検知・PII検出"]
    end

    UI <--> IPC <--> Core
    Scene --> Render
    Capture --> Render
    AI --> Scene
    AI --> Render
    Render --> Preview
    Render --> Output
    Audio --> Output
```

### 差別化 6 要素 × コア設計マッピング

| # | 差別化コンセプト | コア設計での実現方式 | 実装フェーズ |
| :--- | :--- | :--- | :--- |
| 1 | **Flat & Design-First + Magic Move** | 同一 `layer_id` を持つスライド間の座標・サイズ・透明度・角丸を GPU 側で 60fps スプリング補間 | **Phase 1 (MVP)** |
| 2 | **ワンオペ配信コックピット** | YouTube/Twitch チャット取得・ワンクリック画面ピン留めレイヤー・リングバッファ即時切り抜き | **Phase 2** |
| 3 | **オーディオ地獄からの解放** | OS別アプリ音声キャプチャ + `[Monitor / Stream / Record]` 3バス・マトリクス + RNNoise/ラウドネス自動補正 | **Phase 1 (基礎) / Phase 2 (完全版)** |
| 4 | **AI ディレクター** | ローカル Whisper（whisper.cpp / ONNX）リアルタイム字幕・翻訳・声量/コメント急増による自動ハイライト | **Phase 4** |
| 5 | **横・縦同時配信 ＆ URLコラボ** | `wgpu` デュアルレンダーターゲット（16:9 + 9:16 自動リフレーム）+ WebRTC（LiveKit/str0m）ゲストソース | **Phase 3** |
| 6 | **エンジニア・解説特化** | GPU シェーダによる指定ウィンドウ/OCR領域のリアルタイム自動ぼかし、カーソル追従スムーズズーム | **Phase 5** |

---

## Proposed Changes (Phase 1: MVP ワークスペース設計)

まずは `/home/macha/workspace/flat-stream` を **Rust Cargo Workspace + pnpm** のクリーンなモノレポとして初期化し、Phase 1 の縦貫パイプラインを構築します。

### Project Root & Build Configuration

#### [NEW] `LICENSE-APACHE` / `LICENSE-MIT` / `README.md` / `.gitignore`
- OSS 公開前提のデュアルライセンス（`Apache-2.0 OR MIT`）、プロジェクト概要・ビルド手順、Rust/Node/Tauri 標準の `.gitignore` を初期配置（`git init` 含む）。

#### [NEW] `Cargo.toml`
- Rust ワークスペース定義（`crates/flat-core`, `crates/flat-render`, `crates/flat-capture`, `crates/flat-audio`, `crates/flat-output`, `src-tauri`）。
- 共通依存（`tokio`, `serde`, `thiserror`, `tracing`, `uuid`）と `license = "MIT OR Apache-2.0"` を workspace inheritance で一元管理。

#### [NEW] `package.json` / `pnpm-workspace.yaml`
- Tauri v2 CLI、フロントエンドビルドツール（React 19 + Vite + TypeScript + Tailwind CSS + Zustand）、ユニットテスト（Vitest）を定義。

---

### Core Engine Crates (`crates/`)

#### [NEW] `crates/flat-core`
- **Flat Scene Model**:
  - `Project` → `Slides`（従来のシーンに相当）→ `Layers`（画面、カメラ、テキスト、画像、コメントピン留め等）。
  - 階層ネストを廃し、フラットな配列 + `z_index` + `group_id` で管理。
- **Magic Move Animator**:
  - Slide A → Slide B 切替時に、共通の `layer_id` を持つ要素の `Rect (x, y, w, h)`・`opacity`・`corner_radius` をイージング/スプリング補間して毎フレームの描画状態を算出。
- **Preset Engine**:
  - 初回起動時に「ゲーム配信」「雑談・カメラ」「画面解説」の3テンプレートを即座に適用可能。

#### [NEW] `crates/flat-render`
- **`wgpu` GPU Compositor**:
  - クロスプラットフォーム（DX12 / Metal / Vulkan）で動作する軽量 GPU コンポジタ。
  - Phase 1 では 16:9（1920x1080 @ 60fps）のオフスクリーン合成と、角丸・クロップ・シャドウ・透明度合成を実装。
  - 将来の Phase 3（9:16 同時出力）と Phase 5（自動ぼかし・ズームシェーダ）をそのまま乗せられる `RenderGraph` 構造にする。

#### [NEW] `crates/flat-capture`
- **Capture Abstraction (`VideoSource` trait)**:
  - OS ネイティブキャプチャの抽象化（Linux: PipeWire/XDG Portal、Windows: Windows.Graphics.Capture、macOS: ScreenCaptureKit）。
  - Phase 1 では開発・CI検証を高速化するため、**テストパターン／カラーバー仮想ソース** と **実画面・カメラキャプチャ（現行Linux環境で動作確認可能なバックエンド）** を実装。

#### [NEW] `crates/flat-audio`
- **3-Bus Audio Matrix (`Monitor / Stream / Record`)**:
  - 入力ソース（マイク・デスクトップ音声・将来的にアプリ別音声）ごとに 3 つの独立バスへのルーティング ON/OFF とゲインを管理。
  - Phase 1 では `cpal` によるマイク入力＋システム音声取得、簡易リミッター・ノイズゲート、リアルタイム音量メーター（dB）のフロントエンド配信を実装。

#### [NEW] `crates/flat-output`
- **FFmpeg Output Pipeline**:
  - `flat-render` の合成フレームと `flat-audio` の `Stream` / `Record` バス音声をエンコード・多重化。
  - Phase 1 では **ローカル MP4/MKV 録画** と **RTMP 配信（YouTube / Twitch 互換）** を実装（初期実装はローカルの `ffmpeg` プロセスとの高効率パイプ連携または `ffmpeg-next` を採用し、ハードウェアエンコーダ自動検出に対応）。

---

### Desktop App & Frontend (`src-tauri/` & `src/`)

#### [NEW] `src-tauri/`
- Tauri v2 バックエンド。
- `flat-core` の状態操作コマンド（レイヤー追加/移動/リサイズ、スライド切替、プリセット適用、オーディオマトリクス切替、録画/配信開始・停止）。
- プレビュー映像の低遅延転送と、音声レベルメーター・配信ステータス（FPS / ビットレート / ドロップフレーム）のイベント配信。

#### [NEW] `src/`
- **Flat Studio UI**（`ui-ux-pro-max` + `genom` 準拠でデザイン設計）:
  - 中央：Figma ライクなインタラクティブ・キャンバス（ドラッグ移動・リサイズ・スナップガイド・選択ハンドル）。
  - 下部：スライドバー（クリックで Magic Move 遷移プレビュー）＋ワンクリック録画/配信コントロール。
  - 右側：プロパティインスペクタ / 3-Bus オーディオマトリクスパネル切替。

---

## Roadmap (Phase 1 〜 Phase 5)

```mermaid
flowchart LR
    P1["Phase 1: MVP\nFlatキャンバス\nMagic Move\n基本Audioマトリクス\nRTMP配信/録画"] --> P2["Phase 2: ワンオペ&音声\nアプリ別音声分離\nAIノイズ除去\nコメント統合&ピン留め\n即時ショート切り抜き"]
    P2 --> P3["Phase 3: マルチ&コラボ\n16:9 + 9:16 同時配信\nWebRTC URLコラボ\nゲスト独立ソース化"]
    P3 --> P4["Phase 4: AIディレクター\nローカルリアルタイム字幕\n多言語翻訳オーバーレイ\n盛り上がり自動ハイライト"]
    P4 --> P5["Phase 5: 解説・プロ特化\n通知/秘密情報自動ぼかし\n自動ズーム&パン\nキーストローク表示"]
```

---

## Verification Plan

### Automated Tests
Phase 1 実装後、以下のコマンドで自動検証を行います：
1. **Rust コア＆エンジン検証**:
   - `cargo test --workspace`（Magic Move 補間計算、フラットシーン状態遷移、3-Bus オーディオミキシング演算、スナップ計算の単体テスト）
   - `cargo clippy --workspace --all-targets -- -D warnings`
2. **フロントエンド検証**:
   - `pnpm typecheck`
   - `pnpm test`（キャンバス操作状態管理・オーディオマトリクスUIのテスト）
3. **ビルド検証**:
   - `pnpm tauri build --debug`（または開発ビルド `cargo check --workspace` + `pnpm build`）

### Manual Verification
1. アプリ起動 → 初期プリセット（「画面解説」等）が3秒以内に適用され、仮想ソースまたは実画面がプレビュー表示されること。
2. キャンバス上でレイヤーをドラッグ＆リサイズし、別スライドへ切り替えた際に **Magic Move 補間アニメーション** が滑らかに動作すること。
3. 3-Bus オーディオマトリクスで「録画のみミュート」「配信のみON」を切り替えた結果が実際の出力トラックに反映されること。
4. ローカル録画（MP4）を実行し、出力ファイルを再生して映像・音声の同期ズレや破綻がないこと。
5. ローカル RTMP テストエンドポイントへ接続し、フレームドロップなく配信できること。
