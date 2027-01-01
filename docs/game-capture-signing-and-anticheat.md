# Windows ゲームキャプチャの署名と互換性

## リリース担当

### 初回設定

1. 本体リポジトリ machaniconico/flat-stream の Settings → Environments で
   `windows-ev-signing` と空の `windows-unsigned` を作る。実際の信頼境界は Environment の保護設定。
   許可 ref を保護済み main と `v*` タグに限定し、署名担当のレビューを要求する。
   Rulesets でタグの作成・更新・削除を制限し、main への直接 push も制限する。
   タグの対象コミットが main から到達可能で、チェックアウトした SHA とイベントの SHA が一致することを確認する。
   PR、fork、他のブランチでは署名しない。
2. DigiCert KeyLocker に対象の EV 鍵だけを使用できるサービスアカウントを用意する。
   秘密は署名用 Environment secrets にだけ登録する。リポジトリや組織に同名の秘密を置かない。
   `SM_API_KEY` は API キー、`SM_CLIENT_CERT_FILE_B64` は認証用 P12 の Base64、
   `SM_CLIENT_CERT_PASSWORD` はそのパスワード。署名鍵は HSM 内に保持する。
3. 同じ Environment の Variables に、契約済み HTTPS ホスト `SM_HOST`、
   鍵の別名 `SM_KEYPAIR_ALIAS`、許可するリーフ証明書の DER の SHA-256
   （区切りなしの十六進 64 桁）`FLAT_EV_SIGNER_SHA256` を登録する。
   `FLAT_EV_SIGNING_ENFORCED` を小文字の `true` にすると push を含む信頼済み実行で署名が必須になる。
   任意に戻す場合は値を削除する。他の非空値は設定エラー。
4. 署名秘密を使わずに SDK と KSP を導入できるよう、配布条件と閲覧権限を確認し、
   同じリポジトリの管理された Actions 実行で `windows-ev-tools-v1` artifact を用意する。
   直下には DigiCert Windows Clients の `smtools-windows-x64.msi` と
   LunarG の `vulkansdk-windows.exe` だけを置く。導入前に配布元署名・版と SHA-256 を別経路で確認し、
   実行 ID を `FLAT_EV_TOOLS_RUN_ID`、各ハッシュを `SM_TOOLS_SHA256` と
   `VULKAN_SDK_SHA256` に固定する。期限切れ前に同じバイト列で更新する。
   更新時は MSVC 14.44、Windows SDK 10.0.26100.0、PowerShell 7 と合わせて隔離環境で再検証する。
   クライアントは [DigiCert の配布手順](https://docs.digicert.com/en/software-trust-manager/client-tools/tool-packages/windows-clients-installer.html)に従う。

### ビルドと確認

Actions → CI and installers → Run workflow で保護済みタグを選び、`require_ev_signing` にチェックを入れる。
既定はオフ。強制設定もなく秘密が全件空の場合、タグ実行で未署名インストーラーが公開され得る。
未署名実行は既存の同名 Windows 資産を維持する。部分設定・認証失敗・TSA 障害ではジョブを失敗させ公開を停止する。

署名対象 v1 は `app`（本体）、`capture-helper`、`capture-hook`（審査用 DLL）、
`msi` と `nsis`。先頭 3 件を検証してから同じ本体を再ビルドせずにバンドルする。
署名ダイジェストと RFC 3161 タイムスタンプの両方に SHA-256 を使用する。
全件を検証するには Windows 上の隔離したステージで次を実行する。
配置は `scripts/windows-signing-targets.json` に合わせる。

```powershell
node scripts/verify-ev-signing.mjs --root $env:EV_ROOT --expected-signer-sha256 $env:FLAT_EV_SIGNER_SHA256
```

終了値 0 と検証成功を確認する。各ファイルを `Get-FileHash -Algorithm SHA256` で照合し、
配布先の MSI・NSIS と審査 ZIP の展開物が検証済みファイルと一致することを確認する。
各インストーラーを別々のクリーンな Windows にインストールし、本体のハッシュも app と照合する。
審査 ZIP は Release とインストーラーの両方から除外する。署名後の変更、誤った指紋、時刻証明の欠落、
junction は公開しない隔離試験で拒否を確認する。未署名版では実際の WGC 映像を確認する。

| コード | 対応 |
| --- | --- |
| EV_SIGN_SKIPPED | 未署名。必須出荷に使用しない |
| EV_SIGN_VERIFIED | 全件検証成功。コピー照合とジョブ完了を確認 |
| EV_SIGN_CONTEXT_DENIED | リポジトリ・イベント・保護 ref と履歴を確認 |
| EV_SIGN_CONFIG_INVALID | 必須入力と Environment 設定を点検 |
| EV_SIGN_TARGET_INVALID | 対象・形式・リンク・重複を確認してクリーンビルド |
| EV_SIGN_FAILED | KSP、権限、固定 TSA の復旧後に再実行 |
| EV_SIGN_VERIFY_FAILED | 埋め込み署名・EV・失効・時刻・ハッシュを調査 |
| EV_SIGN_CLEANUP_FAILED | 公開を中止し runner の破棄と資格情報の残留を点検 |

秘密漏洩時は出荷を停止し、サービスアカウントを停止して API キーと認証証明書を失効・再発行する。
パスワードを含む秘密をローテーションし、署名履歴と公開物を監査する。
EV 鍵の侵害が疑われる場合は発行者と失効・鍵交換を進め、更新時も別名、指紋、承認範囲を再審査する。
ログやチケットには固定コードと対象 ID だけを記録する。

## ベンダー申請担当

カタログ v1 は 9 ベンダー・43 alias。過去の採用例、地域や配信版の違い、同一タイトルの
複数方式を考慮した保守的な名前照合で、ドライバーの稼働を証明するものではない。
対象または実行一覧に一致すると全行で KernelBlock を適用し、署名・承認にかかわらず WGC に固定する。

| 安定 ID | 代表タイトル・根拠 | 状態 |
| --- | --- | --- |
| easy_anti_cheat | HELLDIVERS 2 の EAC 移行後 | PendingVendorApproval |
| easy_anti_cheat_eos | Fortnite の EAC/EOS 版および汎用名 | PendingVendorApproval |
| battleye | Fortnite の BattlEye 版 | PendingVendorApproval |
| riot_vanguard | VALORANT | WgcOnly |
| ricochet | Call of Duty: Warzone | WgcOnly |
| faceit_ac | Counter-Strike 2 の FACEIT 利用を考慮 | WgcOnly |
| nprotect_gameguard | HELLDIVERS 2 の GameGuard 使用時期 | WgcOnly |
| xigncode3 | Black Desert の採用地域 | WgcOnly |
| ea_javelin | Apex Legends の移行後 | WgcOnly |

PendingVendorApproval は未承認の申請候補、WgcOnly は製品判断で WGC 専用。
Approved は対象範囲を書面で確認済みの場合に限る。現版には該当がない。
開始ごとに判定する。稼働中の再評価は未実装で、将来の製品フック導入前に必要となる。
現製品は署名版も hookAvailable が false で、審査物をロード・登録しない。

各社の公式技術窓口に提出条件を確認し、次の資料をそろえる。

- 公開製品名と版、Windows の版とアーキテクチャ、対象 API・タイトル、キャプチャ機能の説明
- 署名済み審査物の版と SHA-256、EV 発行者名、公開証明書の指紋とタイムスタンプ
- 自社所有の fixture での試験手順、必要最小限のログ、担当者の連絡先

秘密、認証 P12、私的な環境情報は添付しない。書面受領後に版、アーキテクチャ、ハッシュ、発行者、
条件、有効期限、撤回連絡先を内部記録してレビューする。記録なし・範囲外・期限切れ・取消時は未承認に戻す。

## 配信者

「ウィンドウ」から目的のウィンドウを選び、「ゲームキャプチャ（自動：フック失敗時は WGC へ安全フォールバック）」で
「追加」を押す。保護対象、未署名、未承認の場合は Windows のウィンドウキャプチャ（WGC）に自動で切り替わる。
「WGC を開始中…」から「WGC で安全にキャプチャ中」に変わり、映像が表示されることを確認する。
未対応 OS や WGC が利用できない環境では自動モードは表示されない。

映像が出ない場合はゲームをウィンドウ表示またはボーダーレス表示に切り替える。
対象を閉じていた場合は開き直す。「再検出」を押し、対象を選び直してもう一度「追加」を押す。
タイトル側の制限で WGC が使えない場合は「自動モードを終了」を選ぶ。
