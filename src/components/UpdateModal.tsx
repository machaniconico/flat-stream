import { ExternalLink } from "lucide-react";
import { useId } from "react";
import { safeReleaseUrl } from "../lib/updater";
import { isOnAir, useStudio } from "../store/studio";
import { Modal, StatusPill } from "./ui";

export function UpdateModal({ onClose }: { onClose: () => void }) {
  const check = useStudio((s) => s.updateCheck);
  const plan = useStudio((s) => s.updatePlan);
  const error = useStudio((s) => s.updateError);
  const pending = useStudio((s) => s.pending.update);
  const output = useStudio((s) => s.output);
  const canOpen = useStudio((s) => !!s.api.openUpdatePage);
  const { checkForUpdates, prepareUpdateInstall, openUpdatePage } = useStudio.getState();
  const available = check?.status === "updateAvailable";
  const verified = check?.integrity === "verified";
  const locked = isOnAir(output) || !!output?.recordingPaused;
  const integrityId = useId();
  const lockId = useId();
  const reasons = [!verified && integrityId, locked && lockId].filter(Boolean).join(" ");

  return (
    <Modal title="アップデート" onClose={onClose}>
      <div className="space-y-4 text-xs leading-relaxed [overflow-wrap:anywhere]">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <p role="status" aria-label="アップデートの状態" className="text-sm font-semibold">
            {check ? (available ? "新しいバージョンがあります" : "最新バージョンです") : pending && "確認中…"}
          </p>
          {check && (
            <StatusPill tone={verified ? "on" : "warn"}>{verified ? "検証情報あり" : "検証情報なし"}</StatusPill>
          )}
        </div>
        {check && (
          <>
            <dl className="grid grid-cols-2 gap-3 border-y border-line py-3">
              <div>
                <dt className="text-muted">現在のバージョン</dt>
                <dd className="num text-sm">{check.currentVersion}</dd>
              </div>
              <div>
                <dt className="text-muted">最新バージョン</dt>
                <dd className="num text-sm font-semibold">{check.latestVersion}</dd>
              </div>
            </dl>
            <section>
              <h3 className="mb-1 font-semibold">リリースノート</h3>
              <p className="max-h-40 overflow-y-auto whitespace-pre-wrap text-muted" tabIndex={0}>
                {check.notes ?? "リリースノートはありません"}
              </p>
            </section>
          </>
        )}
        {available && !verified && (
          <p id={integrityId} className="text-warn">
            このリリースには署名またはチェックサムがないため、アプリ内からはインストールできません。リリースページから入手してください。
          </p>
        )}
        {available && locked && (
          <p id={lockId} role="status" aria-label="オンエアロック" className="text-warn">
            配信・録画・リプレイ・仮想カメラの出力中はインストールできません。すべて停止してからやり直してください。
          </p>
        )}
        {plan && !locked && (
          <div role="status" aria-label="インストールの準備" className="space-y-2">
            <p>バージョン {plan.version} のインストール準備ができました。この版ではインストーラーを自動実行しません。リリースページから入手してください。</p>
            {plan.sha256 && <p className="text-muted">SHA-256 <code className="block select-text">{plan.sha256}</code></p>}
          </div>
        )}
        {error && <p role="alert" className="text-warn">{error}</p>}
        <div className="flex flex-wrap items-center gap-2 border-t border-line pt-3">
          <a
            className="mr-auto inline-flex items-center gap-1 underline underline-offset-4 pointer-coarse:min-h-11"
            href={safeReleaseUrl(check?.releaseUrl)}
            tabIndex={0}
            target="_blank"
            rel="noopener noreferrer"
            onClick={(event) => {
              if (!canOpen) return;
              event.preventDefault();
              void openUpdatePage();
            }}
          >
            リリースページを開く <ExternalLink size={13} aria-hidden="true" />
          </a>
          <button type="button" className="btn pointer-coarse:min-h-11" disabled={pending} onClick={() => void checkForUpdates()}>
            再確認
          </button>
          {available && (
            <button
              type="button"
              className="btn btn-primary pointer-coarse:min-h-11"
              disabled={!check.installAllowed || locked || pending}
              aria-describedby={reasons || undefined}
              aria-busy={pending}
              onClick={() => void prepareUpdateInstall()}
            >
              インストールを準備
            </button>
          )}
        </div>
      </div>
    </Modal>
  );
}
