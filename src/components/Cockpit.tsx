import { Check, Clapperboard, Flag, MessageSquarePlus, Pin, PinOff, Plus, Smartphone } from "lucide-react";
import { useEffect, useRef, useState, type FormEvent } from "react";
import { formatClock } from "../lib/format";
import { useStudio } from "../store/studio";

function Comments() {
  const comments = useStudio((s) => s.project.comments);
  const list = useRef<HTMLUListElement>(null);
  const [draft, setDraft] = useState("");
  useEffect(() => {
    const node = list.current;
    if (node) node.scrollTop = node.scrollHeight;
  }, [comments.length]);

  const post = (event: FormEvent) => {
    event.preventDefault();
    if (!draft.trim()) return;
    void useStudio.getState().addComment("配信者", draft.trim());
    setDraft("");
  };

  return (
    <section className="section" aria-label="コメント">
      <div className="mb-2 flex items-center justify-between">
        <h3 className="heading">コメント</h3>
        <button type="button" className="btn" onClick={() => void useStudio.getState().simulateComment()}>
          <MessageSquarePlus size={14} />
          コメント擬似受信
        </button>
      </div>
      {comments.length ? (
        <ul ref={list} className="max-h-56 space-y-1 overflow-y-auto">
          {comments.map((comment) => (
            <li
              key={comment.id}
              className={`enter flex items-start gap-2 rounded-md px-2 py-1 ${
                comment.pinned ? "bg-raised ring-1 ring-mon/55 ring-inset" : "hover:bg-raised"
              }`}
            >
              <div className="min-w-0 flex-1">
                <p className="truncate text-[11px] text-muted">
                  {comment.author}
                  <span className="ml-1.5 text-faint">{comment.platform}</span>
                </p>
                <p className="break-words">{comment.message}</p>
              </div>
              <button
                type="button"
                className={`btn btn-icon ${comment.pinned ? "!border-mon text-mon" : "btn-quiet"}`}
                aria-pressed={comment.pinned}
                aria-label={`${comment.author} のコメントを${comment.pinned ? "画面から外す" : "画面にピン留め"}`}
                title={comment.pinned ? "画面から外す" : "画面にピン留め"}
                onClick={() => void useStudio.getState().togglePin(comment.id)}
              >
                {comment.pinned ? <PinOff size={14} /> : <Pin size={14} />}
              </button>
            </li>
          ))}
        </ul>
      ) : (
        <p className="text-muted">まだコメントはありません。</p>
      )}
      <form className="mt-2 flex gap-2" onSubmit={post}>
        <input
          className="field"
          aria-label="手入力コメント"
          placeholder="コメントを手入力"
          value={draft}
          onChange={(event) => setDraft(event.target.value)}
        />
        <button type="submit" className="btn" disabled={!draft.trim()}>
          追加
        </button>
      </form>
    </section>
  );
}

function SubtitleForm() {
  const [form, setForm] = useState({ speaker: "", text: "", translation: "" });
  const enabled = useStudio((s) => s.subtitleEnabled);
  const live = useStudio((s) => (s.subtitle.state === "live" ? s.subtitle.entry : null));
  const set = (key: keyof typeof form) => (event: { target: { value: string } }) =>
    setForm((f) => ({ ...f, [key]: event.target.value }));

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (await useStudio.getState().pushSubtitle(form)) {
      setForm((f) => ({ ...f, text: "", translation: "" }));
    }
  };

  return (
    <section className="section" aria-label="AI字幕">
      <h3 className="heading mb-2">AI字幕（手入力で送出）</h3>
      <form className="space-y-1.5" onSubmit={(event) => void submit(event)}>
        <div className="flex gap-1.5">
          <input className="field !w-24 flex-none" aria-label="話者" placeholder="話者" value={form.speaker} onChange={set("speaker")} />
          <input className="field" aria-label="原文" placeholder="原文" value={form.text} onChange={set("text")} />
        </div>
        <input className="field" aria-label="翻訳" placeholder="翻訳（任意）" value={form.translation} onChange={set("translation")} />
        <div className="flex justify-end gap-2">
          <button type="button" className="btn" onClick={() => void useStudio.getState().clearSubtitle()}>
            字幕をクリア
          </button>
          <button type="submit" className="btn btn-primary" disabled={!form.text.trim()}>
            字幕を表示
          </button>
        </div>
      </form>
      <p role="status" className="mt-1.5 text-[11px] text-muted">
        {!enabled
          ? "字幕オーバーレイは OFF です。"
          : live
            ? `表示中: ${live.text}`
            : "ライブ字幕は送出していません。"}
      </p>
    </section>
  );
}

function Topics() {
  const topics = useStudio((s) => s.project.topics);
  const active = useStudio((s) => s.activeTopicId);
  const done = useStudio((s) => s.completedTopicIds);
  const [title, setTitle] = useState("");

  const add = (event: FormEvent) => {
    event.preventDefault();
    if (!title.trim()) return;
    void useStudio.getState().addTopic(title.trim());
    setTitle("");
  };

  return (
    <section className="section" aria-label="配信トピック">
      <h3 className="heading mb-2">配信トピック</h3>
      {topics.length ? (
        <ul className="space-y-1">
          {topics.map((topic) => {
            const isDone = done.includes(topic.id);
            const isActive = active === topic.id;
            return (
              <li
                key={topic.id}
                className={`flex items-center gap-2 rounded-md px-2 ${isActive ? "bg-raised ring-1 ring-select/60 ring-inset" : ""}`}
              >
                <input
                  type="checkbox"
                  checked={isDone}
                  aria-label={`${topic.title} を完了にする`}
                  onChange={() => void useStudio.getState().toggleTopicDone(topic.id)}
                />
                <button
                  type="button"
                  aria-pressed={isActive}
                  disabled={isDone}
                  onClick={() => void useStudio.getState().toggleActiveTopic(topic.id)}
                  className={`min-h-8 min-w-0 flex-1 truncate text-left ${isDone ? "text-faint line-through" : ""}`}
                >
                  {topic.title}
                </button>
                {isActive && (
                  <span className="flex items-center gap-1 text-[11px] text-select">
                    <Check size={12} />
                    話し中
                  </span>
                )}
              </li>
            );
          })}
        </ul>
      ) : (
        <p className="text-muted">話したい項目を追加しておけます。</p>
      )}
      <form className="mt-2 flex gap-2" onSubmit={add}>
        <input
          className="field"
          aria-label="新しいトピック"
          placeholder="新しいトピック"
          value={title}
          onChange={(event) => setTitle(event.target.value)}
        />
        <button type="submit" className="btn btn-icon !min-h-[30px]" aria-label="トピックを追加" disabled={!title.trim()}>
          <Plus size={14} />
        </button>
      </form>
    </section>
  );
}

function Highlights() {
  const markers = useStudio((s) => s.project.highlights);
  const seconds = useStudio((s) => s.output?.highlightSeconds ?? 0);
  const exporting = useStudio((s) => s.pending.exporting);
  const backend = useStudio((s) => s.api.backend);
  const [label, setLabel] = useState("");
  const [file, setFile] = useState("");

  const add = (event: FormEvent) => {
    event.preventDefault();
    void useStudio.getState().addMarker(label.trim());
    setLabel("");
  };

  const exportClip = (vertical: boolean, markerId: string | null) => {
    const stem = file.trim().replace(/\.(mp4|webm)$/i, "") || `highlight-${Date.now()}`;
    const path = `${stem}-${vertical ? "short" : "wide"}.mp4`;
    void useStudio.getState().exportClip(vertical, markerId, path);
  };

  const buttons = (markerId: string | null, name: string) => (
    <div className="flex gap-1">
      <button
        type="button"
        className="btn !px-2"
        disabled={exporting || seconds <= 0}
        aria-label={`${name}を縦型ショートで書き出し`}
        onClick={() => exportClip(true, markerId)}
      >
        <Smartphone size={13} />
        縦型
      </button>
      <button
        type="button"
        className="btn !px-2"
        disabled={exporting || seconds <= 0}
        aria-label={`${name}を横型クリップで書き出し`}
        onClick={() => exportClip(false, markerId)}
      >
        <Clapperboard size={13} />
        横型
      </button>
    </div>
  );

  return (
    <section className="section" aria-label="ハイライト">
      <h3 className="heading mb-2">ハイライトとクリップ</h3>
      <form className="flex gap-2" onSubmit={add}>
        <input
          className="field"
          aria-label="マーカー名"
          placeholder="マーカー名（任意）"
          value={label}
          onChange={(event) => setLabel(event.target.value)}
        />
        <button type="submit" className="btn">
          <Flag size={14} className="text-warn" />
          マーカー
        </button>
      </form>
      <input
        className="field mt-2"
        aria-label="書き出しファイル名"
        placeholder={`ファイル名（任意。${backend === "tauri" ? "mp4" : "webm、映像のみ"}）`}
        value={file}
        onChange={(event) => setFile(event.target.value)}
      />
      <div className="mt-2 flex items-center justify-between gap-2">
        <span>
          直近の映像 <span className="num">{seconds.toFixed(1)} s</span>
        </span>
        {buttons(null, "直近の映像")}
      </div>
      {seconds <= 0 && (
        <p className="mt-1 text-[11px] text-muted">録画か配信を始めると直近 15 秒を書き出せます。</p>
      )}
      {exporting && (
        <p role="status" className="mt-1 text-[11px] text-mon">
          書き出し中...
        </p>
      )}
      <ul className="mt-2 space-y-1">
        {markers.map((marker) => (
          <li key={marker.id} className="flex items-center justify-between gap-2">
            <span className="min-w-0 truncate" title={marker.label}>
              <span className="num mr-2 text-[11px] text-faint">{formatClock(marker.timestamp_ms)}</span>
              {marker.label}
            </span>
            {buttons(marker.id, marker.label)}
          </li>
        ))}
      </ul>
    </section>
  );
}

export function Cockpit() {
  return (
    <div>
      <Comments />
      <SubtitleForm />
      <Topics />
      <Highlights />
    </div>
  );
}
