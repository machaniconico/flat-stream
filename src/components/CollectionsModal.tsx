import { Copy, FileUp, Trash2 } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { deleteCollection, duplicateCollection, listCollections, loadCollection, saveCollection } from "../lib/collections";
import { MAX_OBS_BYTES } from "../lib/obsImport";
import { isOnAir, useStudio } from "../store/studio";
import { Modal } from "./ui";

async function backup(message: string) {
  const previous = await useStudio.getState().exportJson();
  if (!previous) throw new Error("現在のプロジェクトを退避できないため、切り替えを中止しました。");
  return {
    message,
    action: {
      label: "元に戻す",
      run: () => {
        void useStudio.getState().importJson(previous)
          .then((error) => error && useStudio.getState().notify("error", error));
      },
    },
  };
}

export function CollectionsModal({ onClose }: { onClose: () => void }) {
  const obsInput = useRef<HTMLInputElement>(null);
  const feedback = useRef<HTMLDivElement>(null);
  const [warnings, setWarnings] = useState<string[]>([]);
  const [names, setNames] = useState(listCollections);
  const [draft, setDraft] = useState("");
  const [confirm, setConfirm] = useState<string | null>(null);
  const [message, setMessage] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const live = useStudio((s) => isOnAir(s.output));
  const pending = useStudio((s) => s.pending.project || s.pending.recording || s.pending.streaming || s.pending.replay || s.pending.virtualCamera);
  const name = draft.trim();

  useEffect(() => {
    if (!busy && (error || warnings.length)) feedback.current?.focus();
  }, [busy, error, warnings]);

  const run = async (task: () => boolean | Promise<boolean | string>, success = "") => {
    if (busy || pending) return;
    setBusy(true);
    setError("");
    setMessage("");
    setWarnings([]);
    try {
      const result = await task();
      setNames(listCollections());
      setConfirm(null);
      if (result !== false) setMessage(typeof result === "string" ? result : success);
      else setError("端末に保存できません。変更はこのセッションでのみ有効です。");
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Modal title="コレクション" onClose={() => !busy && onClose()}>
      <fieldset disabled={busy || pending} className="min-w-0 space-y-3">
        <form className="flex items-end gap-2" onSubmit={(e) => {
          e.preventDefault();
          if (!name) return;
          void run(async () => {
            const json = await useStudio.getState().exportJson();
            if (!json) throw new Error("プロジェクトを書き出せません。");
            const saved = saveCollection(name, json);
            setDraft("");
            return saved;
          }, `「${name}」を保存しました`);
        }}>
          <label className="min-w-0 flex-1">
            <span className="label">コレクション名</span>
            <input data-autofocus className="field" value={draft} onChange={(e) => setDraft(e.target.value)} />
          </label>
          <button type="submit" className="btn btn-primary" disabled={!name}>
            {names.includes(name) ? "上書き保存" : "現在の設定を保存"}
          </button>
        </form>
        <input ref={obsInput} type="file" hidden accept=".json" disabled={live} aria-label="OBS シーンコレクション JSON"
          onChange={(event) => {
            const file = event.currentTarget.files?.[0];
            event.currentTarget.value = "";
            if (!file || live) return;
            void run(async () => {
              if (file.size > MAX_OBS_BYTES) throw new Error("OBS JSON は 10 MiB 以下にしてください。");
              const json = await file.text();
              const toast = await backup("OBS シーンコレクションを読み込みました");
              const report = await useStudio.getState().importObsCollection(json, toast);
              if (report.warnings.length || report.unsupported_sources.length) {
                setWarnings(report.warnings.length ? report.warnings :
                  report.unsupported_sources.map(source => `未対応のソース「${source}」`));
              } else {
                onClose();
              }
              return `${report.imported_slides} シーン、${report.imported_layers} レイヤーを読み込みました。`;
            });
          }}
        />
        <button type="button" className="btn" disabled={live} onClick={() => obsInput.current?.click()}>
          <FileUp size={14} aria-hidden="true" />OBS JSON を読み込む
        </button>
        <p className="text-muted">OBS の画面・ウィンドウ・カメラは、読み込み後にソースを選び直してください。</p>
        {live ? <p className="text-warn">切替には録画・配信・仮想カメラ・リプレイを停止してください。</p> :
          <p className="text-muted">読み込みや切り替えで現在の未保存の変更は失われます。</p>}
        {error && <div ref={feedback} tabIndex={-1} role="alert" className="break-words text-warn">{error}</div>}
        <p role="status" className="break-words text-muted">{busy ? "処理中…" : message}</p>
        {warnings.length > 0 && (
          <div ref={feedback} tabIndex={-1} role="alert" className="break-words text-warn">
            <p>読み込み時の警告（{warnings.length}件）</p>
            <ul className="max-h-40 overflow-auto" tabIndex={0}>
              {warnings.slice(0, 50).map((warning, i) => <li key={i}>{warning}</li>)}
              {warnings.length > 50 && <li>ほか {warnings.length - 50} 件</li>}
            </ul>
          </div>
        )}
        {!names.length && <p className="text-muted">保存済みのコレクションはありません。</p>}
        <ul>
          {names.map((item) => (
            <li key={item} className="flex items-center gap-2 border-t border-line py-2">
              <span className="min-w-0 flex-1 truncate" title={item}>{item}</span>
              {confirm === item ? <>
                <button className="btn text-rec" onClick={() => void run(() => deleteCollection(item), "削除しました")}>削除する</button>
                <button className="btn" onClick={() => setConfirm(null)}>やめる</button>
              </> : <>
                <button className="btn" aria-label={`${item} に切り替え`} disabled={live} onClick={() => void run(async () => {
                  const toast = await backup(`「${item}」に切り替えました`);
                  const failure = await useStudio.getState().importJson(loadCollection(item), toast);
                  if (failure) throw new Error(failure);
                  onClose();
                  return true;
                }, "")}>切り替え</button>
                <button className="btn btn-icon btn-quiet" title="複製" aria-label={`${item} を複製`}
                  onClick={() => void run(() => duplicateCollection(item), "複製しました")}><Copy size={14} /></button>
                <button className="btn btn-icon btn-quiet" title="削除" aria-label={`${item} を削除`}
                  onClick={() => setConfirm(item)}><Trash2 size={14} /></button>
              </>}
            </li>
          ))}
        </ul>
      </fieldset>
    </Modal>
  );
}
