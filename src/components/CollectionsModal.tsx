import { Copy, Trash2 } from "lucide-react";
import { useState } from "react";
import { deleteCollection, duplicateCollection, listCollections, loadCollection, saveCollection } from "../lib/collections";
import { isOnAir, useStudio } from "../store/studio";
import { Modal } from "./ui";

export function CollectionsModal({ onClose }: { onClose: () => void }) {
  const [names, setNames] = useState(listCollections);
  const [draft, setDraft] = useState("");
  const [confirm, setConfirm] = useState<string | null>(null);
  const [message, setMessage] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const live = useStudio((s) => isOnAir(s.output));
  const pending = useStudio((s) => s.pending.project || s.pending.recording || s.pending.streaming || s.pending.replay);
  const name = draft.trim();

  const run = async (task: () => boolean | Promise<boolean>, success: string) => {
    if (busy || pending) return;
    setBusy(true);
    setError("");
    setMessage("");
    try {
      const persisted = await task();
      setNames(listCollections());
      setConfirm(null);
      if (persisted) setMessage(success);
      else setError("端末に保存できません。変更はこのセッションでのみ有効です。");
    } catch (e) {
      setError(String(e));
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
        {live ? <p className="text-warn">切替には録画・配信・仮想カメラ・リプレイを停止してください。</p> :
          names.length > 0 && <p className="text-muted">切り替えると現在の未保存の変更は失われます。</p>}
        {error && <p role="alert" className="break-words text-warn">{error}</p>}
        <p role="status" className="break-words text-muted">{busy ? "処理中…" : message}</p>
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
                  const previousJson = await useStudio.getState().exportJson();
                  if (!previousJson) throw new Error("現在のプロジェクトを退避できないため、切り替えを中止しました。");
                  const failure = await useStudio.getState().importJson(loadCollection(item), {
                    message: `「${item}」に切り替えました`,
                    action: {
                      label: "元に戻す",
                      run: () => {
                        void useStudio.getState().importJson(previousJson)
                          .then((error) => error && useStudio.getState().notify("error", error));
                      },
                    },
                  });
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
