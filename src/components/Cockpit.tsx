import { SubtitleStyleSelect } from "./SubtitleStyleSelect";
import { oauthError } from "../lib/oauth";
import { clipPath } from "../lib/clipBuffer";
import { Check, Clapperboard, Flag, MessageSquarePlus, Pin, PinOff, Play, Plus, Smartphone, Trash2 } from "lucide-react";
import { useEffect, useId, useRef, useState, type FormEvent, type KeyboardEvent } from "react";
import { formatClock } from "../lib/format";
import { PrivateInput } from "./PrivateInput";
import { translationEndpoints, validTranslationEndpoint } from "../lib/translation";
import { DIGEST_LIMIT, type ChatPlatform, type TranslationProvider, type WhisperMode, type WhisperModelInfo, type SubtitleFormat } from "../lib/types";
import { defaultDirector } from "../lib/presets";
import { isOnAir, makeId, useStudio } from "../store/studio";
import { GuestList } from "./Guest";
import { Disclosure, NumberField, Slider, Segmented, StatusPill } from "./ui";

const PLATFORMS: { value: ChatPlatform; label: string }[] = [
  { value: "twitch", label: "Twitch" },
  { value: "youtube", label: "YouTube" },
];

const MODES: { value: WhisperMode; label: string }[] = [
  { value: "cli", label: "CLI" },
  { value: "server", label: "Server" },
];

const DEFAULT_WHISPER_URL = "http://127.0.0.1:8080/inference";
const VISIBLE_COMMENTS = 200;

/** 稼働中の入力欄は readOnly。Enter で停止が暴発しないようにする */
const blockEnter = (blocked: boolean) => (event: KeyboardEvent<HTMLFormElement>) => {
  if (blocked && event.key === "Enter" && event.target instanceof HTMLInputElement) {
    event.preventDefault();
  }
};

function LiveChat() {
  const status = useStudio((s) => s.chatStatus);
  const connecting = useStudio((s) => s.chatConnecting);
  const pending = useStudio((s) => s.pending.chat);
  const connected = status?.connected ?? false;
  const active = connected || connecting;
  const [platform, setPlatform] = useState<ChatPlatform>(status?.platform ?? "twitch");
  const [target, setTarget] = useState(status?.target ?? "");
  // API キーは画面内にだけ持ち、ストアやプロジェクトには保存しない
  const [apiKey, setApiKey] = useState("");
  const [failure, setFailure] = useState<string | null>(null);
  const errorId = useId();
  const statusId = useId();

  const youtube = platform === "youtube";
  const [useAccount, setUseAccount] = useState(true);
  const account = useStudio((s) => s.api.connectChatWithOauth &&
    s.oauthStatus?.accounts.find((a) => a.provider === platform && a.phase === "connected"));
  const linked = !!account && useAccount;
  const lastError = status?.lastError;
  useEffect(() => {
    const refresh = () => {
      const studio = useStudio.getState();
      if (studio.oauthStatus?.accounts.some((a) => a.phase === "pending")) void studio.refreshOauth();
    };
    refresh();
    window.addEventListener("focus", refresh);
    return () => window.removeEventListener("focus", refresh);
  }, []);
  const error = failure ?? (active ? null : lastError?.startsWith("OAUTH_") ? oauthError(lastError) : lastError);
  useEffect(() => {
    if (lastError?.startsWith("OAUTH_")) void useStudio.getState().refreshOauth();
  }, [lastError]);
  const name = status?.target
    ? status.platform === "twitch"
      ? `#${status.target}`
      : status.target
    : "";
  const label = connected
    ? `接続中: ${name} (${status!.receivedCount}件)`
    : connecting
      ? `接続試行中: ${name}`
      : error
        ? "接続エラー"
        : "未接続";

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setFailure(null);
    if (active) {
      await useStudio.getState().disconnectChat();
      return;
    }
    const message = await useStudio
      .getState()
      .connectChat({ platform, target: linked ? "" : target.trim(), apiKey: youtube && !linked ? apiKey : null }, linked);
    setFailure(message);
  };

  return (
    <Disclosure
      title="ライブチャット"
      defaultOpen={active}
      status={
        <span id={statusId} role="status" aria-atomic="true" className="flex min-w-0">
          <StatusPill tone={connected ? "on" : connecting ? "wait" : error ? "warn" : "idle"}>
            {label}
          </StatusPill>
        </span>
      }
      notice={
        error && (
          <p id={errorId} role="alert" className="px-2 pb-1.5 text-[11px] break-words text-warn">
            {error}
          </p>
        )
      }
    >
      <form
        aria-busy={pending || connecting}
        className="space-y-1.5"
        onSubmit={(event) => void submit(event)}
        onKeyDown={blockEnter(active)}
      >
        <Segmented
          label="配信プラットフォーム"
          value={platform}
          options={PLATFORMS}
          disabled={active}
          onChange={(next) => {
            setPlatform(next);
            setUseAccount(true);
            setTarget("");
            setFailure(null);
          }}
        />
        {account && <label className="flex items-center gap-2 text-xs pointer-coarse:min-h-11">
          <input type="checkbox" checked={useAccount} disabled={active || pending} aria-describedby={statusId}
            onChange={(e) => { setUseAccount(e.target.checked); setFailure(null); }} />
          連携アカウントを使う
        </label>}
        {!(youtube && linked) && <label className="block">
          <span className="label">{youtube ? "動画 ID または Chat ID" : "チャンネル名"}</span>
          <input
            className="field read-only:text-muted pointer-coarse:min-h-11"
            value={linked ? account.accountName ?? "" : target}
            readOnly={linked || active}
            autoComplete="off"
            spellCheck={false}
            aria-invalid={failure ? true : undefined}
            aria-describedby={error ? errorId : undefined}
            onChange={(event) => {
              setTarget(event.target.value);
              setFailure(null);
            }}
          />
        </label>}
        {youtube && !linked && (
          <label className="block">
            <span className="label">YouTube API キー</span>
            <input
              type="password"
              className="field read-only:text-muted"
              value={apiKey}
              readOnly={active}
              autoComplete="off"
              onChange={(event) => {
                setApiKey(event.target.value);
                setFailure(null);
              }}
            />
          </label>
        )}
        <div className="flex justify-end">
          <button
            type="submit"
            className="btn pointer-coarse:min-h-11"
            disabled={pending || (!active && !linked && (!target.trim() || (youtube && !apiKey.trim())))}
          >
            {active ? "チャットを切断" : "チャットに接続"}
          </button>
        </div>
      </form>
    </Disclosure>
  );
}

function WhisperModels({ disabled, onSelect, onDelete }: {
  disabled: boolean;
  onSelect: (path: string) => void;
  onDelete: (path: string) => void;
}) {
  const api = useStudio((s) => s.api);
  const [models, setModels] = useState<WhisperModelInfo[]>([]);
  const [busy, setBusy] = useState<string | null>(null);
  const [failure, setFailure] = useState("");
  const [listError, setListError] = useState("");
  const [retry, setRetry] = useState(0);
  const polling = Boolean(busy) || models.some((m) => m.downloading);

  useEffect(() => {
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout>;
    const refresh = async () => {
      try {
        const list = await api.listWhisperModels();
        if (!cancelled) {
          setModels(list);
          setListError("");
        }
      } catch (error) {
        if (!cancelled) setListError(String(error));
      }
      if (polling && !cancelled) timer = setTimeout(refresh, 400);
    };
    void refresh();
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [api, polling, retry]);

  const change = async (model: WhisperModelInfo) => {
    setFailure("");
    setBusy(model.id);
    try {
      const result = model.installed
        ? await api.deleteWhisperModel(model.id)
        : await api.downloadWhisperModel(model.id);
      setModels((list) => list.map((m) => m.id === result.id ? result : m));
      if (model.installed && model.modelPath) onDelete(model.modelPath);
      else if (result.modelPath) onSelect(result.modelPath);
    } catch (error) {
      setFailure(String(error));
    } finally {
      setBusy(null);
    }
  };

  return (
    <div className="space-y-1.5">
      {api.backend === "browser" && <p className="text-xs text-muted">ブラウザ版ではモデルの導入をシミュレートします。</p>}
      {(failure || listError) && <p role="alert" className="break-words text-warn">{failure || listError}</p>}
      {listError && <button type="button" className="btn"
        onClick={() => { setListError(""); setRetry(retry + 1); }}>再読み込み</button>}
      {!models.length && !listError && <p role="status" className="text-xs text-muted">モデルを確認中…</p>}
      <ul className="divide-y divide-line">
        {models.map((m) => (
          <li key={m.id} aria-label={`Whisper モデル ${m.id}`} className="space-y-1 py-1.5 text-xs">
            <div className="flex flex-wrap items-baseline gap-x-2">
              <strong>{m.id}</strong>
              <span>{m.label}</span>
              <span className="num text-muted">{Math.ceil(m.sizeBytes / 1048576)} MiB</span>
            </div>
            <div className="flex flex-wrap items-center gap-1.5">
              <span className="mr-auto text-muted">{m.installed ? "導入済み" : "未導入"}</span>
              {m.installed && <button type="button" className="btn" disabled={disabled || !!busy || !m.modelPath}
                onClick={() => m.modelPath && onSelect(m.modelPath)}>適用</button>}
              <button type="button" className="btn" disabled={disabled || !!busy || m.downloading}
                onClick={() => void change(m)}>{m.installed ? "削除" : "ワンクリック DL"}</button>
            </div>
            {(m.downloading || (busy === m.id && !m.installed)) && (
              <div className="flex items-center gap-2">
                <progress className="min-w-0 flex-1" aria-label={`${m.id} のダウンロード`}
                  value={m.totalBytes ? m.downloadedBytes : undefined} max={m.totalBytes ?? m.sizeBytes} />
                <span className="num">{(m.downloadedBytes / 1048576).toFixed(1)} MiB</span>
              </div>
            )}
          </li>
        ))}
      </ul>
    </div>
  );
}

function SubtitleExport() {
  const api = useStudio((s) => s.api);
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState("");
  const [saved, setSaved] = useState("");
  const save = async (format: SubtitleFormat) => {
    setBusy(true);
    setFailure("");
    setSaved("");
    try {
      const result = await api.exportSubtitles(format);
      setSaved(`${result.cueCount} 件の字幕を書き出しました（${result.path}）`);
    } catch (error) {
      setFailure(String(error));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="mt-2 space-y-1.5 border-t border-line pt-2">
      <div className="flex flex-wrap gap-2">
        <button type="button" className="btn" disabled={busy} onClick={() => void save("srt")}>SRT 書き出し</button>
        <button type="button" className="btn" disabled={busy} onClick={() => void save("vtt")}>VTT 書き出し</button>
      </div>
      {failure && <p role="alert" className="break-words text-warn">{failure}</p>}
      {saved && <p role="status" className="break-all text-xs text-muted">{saved}</p>}
    </div>
  );
}

function AutoSubtitle({ speaker }: { speaker: string }) {
  const status = useStudio((s) => s.whisperStatus);
  const pending = useStudio((s) => s.pending.whisper);
  const cliDetected = useStudio((s) => s.capabilities?.whisperCliAvailable ?? false);
  const running = status?.running ?? false;
  const [mode, setMode] = useState<WhisperMode>(status?.mode ?? "cli");
  const [language, setLanguage] = useState(status?.language || "ja");
  const [modelPath, setModelPath] = useState("");
  const [serverUrl, setServerUrl] = useState(DEFAULT_WHISPER_URL);
  const [failure, setFailure] = useState<string | null>(null);
  const errorId = useId();
  const endpointErrorId = useId();
  const keyNoteId = useId();
  const [provider, setProvider] = useState<TranslationProvider>("off");
  const [targetLanguage, setTargetLanguage] = useState("en");
  const [endpoint, setEndpoint] = useState("");
  const [model, setModel] = useState("llama3.2");
  const [apiKey, setApiKey] = useState("");
  const translating = provider !== "off";
  const invalidEndpoint = translating && !validTranslationEndpoint(endpoint);
  const missingDeepLKey = provider === "deep_l" && !apiKey.trim();

  const cli = mode === "cli";
  const canStart = Boolean((cli ? modelPath : serverUrl).trim())
    && !invalidEndpoint && !missingDeepLKey;
  const cliMissing = cli && !running && !cliDetected && status?.cliAvailable === false;
  const error = failure ?? status?.lastError ?? null;
  const transcript = status?.lastTranscript ?? null;
  const label = running ? "稼働中" : error ? "エラー" : cliMissing ? "cli未検出" : "停止中";

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setFailure(null);
    if (running) {
      await useStudio.getState().stopWhisper();
      return;
    }
    if (!canStart) return;
    const message = await useStudio.getState().startWhisper({
      ...(translating && {
        translation: {
          provider,
          targetLanguage,
          endpointUrl: endpoint,
          model: provider === "open_ai_compatible" ? model.trim() || "llama3.2" : null,
          apiKey: apiKey.trim() || null,
          timeoutMs: 5000,
        },
      }),
      mode,
      modelPath: cli ? modelPath.trim() : null,
      serverUrl: cli ? null : serverUrl.trim(),
      language,
      speaker: speaker.trim() || "配信者",
      segmentSeconds: 3,
      vadThresholdDb: -45,
    });
    setFailure(message);
  };

  return (
    <Disclosure
      title="自動字幕 (Whisper)"
      defaultOpen={running}
      status={
        <span role="status" className="flex min-w-0">
          <StatusPill tone={running ? "on" : error || cliMissing ? "warn" : "idle"}>{label}</StatusPill>
        </span>
      }
      notice={
        (error || transcript || status?.lastTranslation || status?.translationError) && (
          <div className="space-y-0.5 px-2 pb-1.5 text-[11px] break-words">
            {transcript && <p className="line-clamp-2 text-muted">直近の認識: {transcript}</p>}
            {status?.lastTranslation && (
              <p className="line-clamp-2">直近の翻訳: {status.lastTranslation}</p>
            )}
            {status?.translationError && (
              <p role="alert" className="text-warn">翻訳エラー: {status.translationError}</p>
            )}
            {error && (
              <p id={errorId} role="alert" className="text-warn">
                {error}
              </p>
            )}
          </div>
        )
      }
    >
      <form className="space-y-1.5" onSubmit={(event) => void submit(event)} onKeyDown={blockEnter(running)}>
        <div className="flex items-center justify-between gap-2">
          <Segmented
            label="Whisper の実行方式"
            value={mode}
            options={MODES}
            disabled={running}
            onChange={(next) => {
              setMode(next);
              setFailure(null);
            }}
          />
          <label className="flex items-center gap-1.5">
            <span className="text-[11px] text-muted">言語</span>
            <select
              className="field !w-20"
              value={language}
              disabled={running}
              onChange={(event) => setLanguage(event.target.value)}
            >
              <option value="ja">ja</option>
              <option value="en">en</option>
              <option value="auto">auto</option>
            </select>
          </label>
        </div>
        <label className="block">
          <span className="label">{cli ? "モデルファイルのパス" : "Whisper サーバー URL"}</span>
          <input
            className="field num read-only:text-muted"
            value={cli ? modelPath : serverUrl}
            placeholder={cli ? "/path/to/ggml-model.bin" : DEFAULT_WHISPER_URL}
            readOnly={running}
            autoComplete="off"
            spellCheck={false}
            aria-invalid={failure ? true : undefined}
            aria-describedby={error ? errorId : undefined}
            onChange={(event) => {
              (cli ? setModelPath : setServerUrl)(event.target.value);
              setFailure(null);
            }}
          />
        </label>
        {cli && <WhisperModels disabled={running || pending}
          onSelect={(path) => { setModelPath(path); setFailure(null); }}
          onDelete={(path) => setModelPath((current) => current === path ? "" : current)} />}
        {running && !translating && status?.translationTargetLanguage ? (
          <p className="text-xs text-muted">リアルタイム翻訳中（{status.translationTargetLanguage}）</p>
        ) : (
          <fieldset className="min-w-0 space-y-1.5 border-t border-line pt-1.5" disabled={running || pending}>
            <legend className="sr-only">翻訳設定</legend>
            <label className="block">
              <span className="label">リアルタイム翻訳</span>
              <select className="field" value={provider} onChange={(event) => {
                const next = event.target.value as TranslationProvider;
                setProvider(next);
                setEndpoint(translationEndpoints[next]);
                setApiKey("");
                setFailure(null);
              }}>
                <option value="off">OFF</option>
                <option value="open_ai_compatible">ローカル LLM (OpenAI互換)</option>
                <option value="deep_l">DeepL</option>
              </select>
            </label>
            {translating && (
              <>
                <div className="flex gap-1.5">
                  <label className="w-20 shrink-0">
                    <span className="label">翻訳先言語</span>
                    <select className="field" value={targetLanguage} onChange={(e) => setTargetLanguage(e.target.value)}>
                      {["en", "ja", "zh", "ko", "es", "fr", "de"].map((code) => (
                        <option key={code} value={code}>{code}</option>
                      ))}
                    </select>
                  </label>
                  {provider === "open_ai_compatible" && (
                    <label className="min-w-0 flex-1">
                      <span className="label">モデル名</span>
                      <input className="field" value={model} placeholder="llama3.2" onChange={(e) => setModel(e.target.value)} />
                    </label>
                  )}
                </div>
                <label className="block">
                  <span className="label">翻訳エンドポイント URL</span>
                  <input className="field num" value={endpoint} autoComplete="off" spellCheck={false}
                    aria-invalid={invalidEndpoint} aria-describedby={invalidEndpoint ? endpointErrorId : undefined}
                    onChange={(e) => {
                      setEndpoint(e.target.value);
                      setApiKey("");
                      setFailure(null);
                    }} />
                </label>
                {invalidEndpoint && (
                  <p id={endpointErrorId} role="alert" className="text-xs text-warn">
                    HTTPS またはローカルの HTTP URL を入力してください。
                  </p>
                )}
                <label className="block">
                  <span className="label">翻訳 API キー{provider === "open_ai_compatible" && "（任意）"}</span>
                  <PrivateInput className="field" type="password" value={apiKey} aria-describedby={keyNoteId}
                    required={provider === "deep_l"} onChange={(e) => setApiKey(e.target.value)} />
                </label>
                <p id={keyNoteId} className="text-xs text-muted">
                  {missingDeepLKey && (
                    <span className="block">DeepL で開始するには API キーが必要です。</span>
                  )}
                  API キーはメモリ内でのみ保持し、プロジェクトファイルには保存しません。
                </p>
              </>
            )}
          </fieldset>
        )}
        <div className="flex justify-end">
          <button
            type="submit"
            className="btn"
            disabled={pending || (!running && !canStart)}
          >
            {running ? "自動字幕を停止" : "自動字幕を開始"}
          </button>
        </div>
      </form>
    </Disclosure>
  );
}

function Comments() {
  const comments = useStudio((s) => s.project.comments);
  const list = useRef<HTMLUListElement>(null);
  // 遡って読んでいる間は、新着で末尾へ引き戻さない
  const follow = useRef(true);
  const [draft, setDraft] = useState("");
  useEffect(() => {
    const node = list.current;
    if (node && follow.current) node.scrollTop = node.scrollHeight;
  }, [comments.length]);

  // ライブチャットは増え続けるので描画は直近分に絞る。ピン留めは外せるよう常に残す
  const oldest = comments.length - VISIBLE_COMMENTS;
  const shown =
    oldest > 0 ? comments.filter((comment, index) => comment.pinned || index >= oldest) : comments;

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
      <div className="mb-2">
        <LiveChat />
      </div>
      {comments.length ? (
        <ul
          ref={list}
          className="max-h-56 space-y-1 overflow-y-auto"
          onScroll={(event) => {
            const node = event.currentTarget;
            follow.current = node.scrollHeight - node.scrollTop - node.clientHeight < 24;
          }}
        >
          {shown.map((comment) => (
            <li
              key={comment.id}
              className={`enter flex items-start gap-2 rounded-md px-2 py-1 ${
                comment.pinned ? "selected-row border" : "border border-transparent hover:bg-raised"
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
                className="btn btn-icon btn-quiet"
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
      <h3 className="heading mb-2">AI字幕</h3>
      <div className="mb-2 space-y-2">
        <AutoSubtitle speaker={form.speaker} />
        <SubtitleStyleSelect />
      </div>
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
            ? `表示中: ${live.text}${live.translation?.trim() ? ` / ${live.translation}` : ""}`
            : "ライブ字幕は送出していません。"}
      </p>
      <SubtitleExport />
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
                className={`flex items-center gap-2 rounded-md px-2 ${isActive ? "selected-row border" : "border border-transparent"}`}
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
  const [includeSubtitles, setIncludeSubtitles] = useState(false);
  const [orientation, setOrientation] = useState<"portrait" | "landscape">("portrait");
  const digest = markers.slice(0, DIGEST_LIMIT);

  const add = (event: FormEvent) => {
    event.preventDefault();
    void useStudio.getState().addMarker(label.trim());
    setLabel("");
  };

  const exportClip = (vertical: boolean, markerId: string | null) => {
    setOrientation(vertical ? "portrait" : "landscape");
    const path = clipPath(vertical, file);
    void useStudio.getState().exportClip(vertical, markerId, path, includeSubtitles);
  };

  const buttons = (markerId: string | null, name: string) => (
    <div className="flex gap-1">
      <button
        type="button"
        className="btn !px-2 pointer-coarse:min-h-11"
        disabled={exporting || seconds <= 0}
        aria-label={`${name}を${includeSubtitles ? "字幕付き 9:16 ショート" : "縦型ショート"}で書き出し`}
        onClick={() => exportClip(true, markerId)}
      >
        <Smartphone size={13} aria-hidden="true" />
        {includeSubtitles ? "字幕付き 9:16" : "縦型"}
      </button>
      <button
        type="button"
        className="btn !px-2 pointer-coarse:min-h-11"
        disabled={exporting || seconds <= 0}
        aria-label={`${name}を${includeSubtitles ? "字幕付き " : ""}横型クリップで書き出し`}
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
      <label className="mt-1 flex min-h-8 items-center gap-2 pointer-coarse:min-h-11">
        <input
          type="checkbox"
          checked={includeSubtitles}
          disabled={exporting}
          onChange={(event) => setIncludeSubtitles(event.target.checked)}
        />
        字幕を含める
      </label>
      <div className="mt-2 flex flex-wrap items-center justify-between gap-2">
        <span>
          直近の映像 <span className="num">{seconds.toFixed(1)} s</span>
        </span>
        {buttons(null, "直近の映像")}
      </div>
      <div className="mt-3 flex flex-wrap items-center justify-between gap-2">
        <span>一括書き出しの向き</span>
        <Segmented
          label="一括書き出しの向き"
          value={orientation}
          options={[{ value: "portrait", label: "縦型" }, { value: "landscape", label: "横型" }]}
          disabled={exporting}
          onChange={setOrientation}
        />
      </div>
      <button
        type="button"
        className="btn mt-2 w-full !whitespace-normal pointer-coarse:min-h-11"
        aria-label={`ダイジェスト一括書き出し（${digest.length} 件）`}
        disabled={exporting || seconds <= 0 || !digest.length}
        aria-busy={exporting}
        onClick={() => void useStudio.getState().exportHighlightDigest(
          null, orientation === "portrait", digest.map((marker) => marker.id), includeSubtitles,
        )}
      >
        <span>ダイジェスト一括書き出し（<span className="num">{digest.length}</span> 件）</span>
      </button>
      {markers.length > DIGEST_LIMIT && (
        <p className="mt-1 text-xs text-warn">先頭の <span className="num">{DIGEST_LIMIT}</span> 件を書き出します。</p>
      )}
      {seconds <= 0 && (
        <p className="mt-1 text-[11px] text-muted">リプレイ、録画、配信のいずれかを開始すると書き出せます。</p>
      )}
      {exporting && (
        <p role="status" className="mt-1 text-[11px] text-mon">
          書き出し中...
        </p>
      )}
      <ul className="mt-2 space-y-1">
        {markers.map((marker) => (
          <li key={marker.id} className="flex flex-wrap items-center justify-between gap-2">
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

const defaults = defaultDirector();

function OsMonitor() {
  const status = useStudio((s) => s.osMonitorStatus);
  const pending = useStudio((s) => s.osMonitorPending);
  const error = useStudio((s) => s.osMonitorError) ?? status?.lastError;
  const { startOsMonitor, stopOsMonitor } = useStudio.getState();
  const running = status?.running;
  const masked = status?.privacyMasked;
  const message = masked
    ? `保護発動中・一致したキーワード「${status.matchedKeyword ?? "非表示"}」`
    : running ? status.activeWindowLabel ?? "ウィンドウ情報を待っています。" : "OS 監視は停止中です。";
  return (
    <section aria-label="OS 監視" className="mt-3 space-y-2 border-t border-line pt-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <button type="button" className="btn pointer-coarse:min-h-11" disabled={pending}
          aria-busy={pending} onClick={() => void (running ? stopOsMonitor() : startOsMonitor())}>
          {running ? "OS 監視を停止" : "OS 監視を開始"}
        </button>
        <StatusPill tone={masked ? "warn" : running ? "on" : "idle"}>
          {masked ? "保護発動中" : running ? "監視中" : "停止中"}
        </StatusPill>
      </div>
      <p className="text-xs leading-relaxed text-muted [overflow-wrap:anywhere]">
        {message}
        {status?.smartZoomActive && <span className="block text-ink">クリック位置にズーム中</span>}
      </p>
      {status && !status.supported && (
        <p role="status" className="text-xs text-warn">この環境では OS の自動検出は非対応です。シミュレーションのみ利用できます。</p>
      )}
      {error && <p role="alert" className="text-xs text-warn">{error}</p>}
    </section>
  );
}

function PrivacyGuard() {
  const config = useStudio((s) => s.project.privacy_guard ?? defaults.privacy_guard);
  const update = useStudio((s) => s.updatePrivacyGuard);
  const hint = useId();
  const notificationHint = useId();
  // Keep separators and IME input intact until the field loses focus.
  const [draft, setDraft] = useState<string>();
  return (
    <div className="space-y-2 border-t border-line pt-2">
      <label className="flex min-h-8 items-center gap-2 font-medium pointer-coarse:min-h-11">
        <input type="checkbox" checked={config.enabled} onChange={(e) => update({ enabled: e.target.checked })} />
        自動プライバシー保護
      </label>
      <p className="text-xs text-muted">検出対象は前面ウィンドウのタイトルのみです。背面のウィンドウや他のモニターの表示内容は検出対象外です。キーワードが一致すると映像全体をぼかします。</p>
      <label className="flex min-h-8 items-center gap-2 pointer-coarse:min-h-11">
        <input type="checkbox" checked={config.blur_notifications} aria-describedby={notificationHint}
          onChange={(e) => update({ blur_notifications: e.target.checked })} />
        通知をぼかす
      </label>
      <p id={notificationHint} className="text-xs text-muted">（未対応: 現在は設定の保存のみ。OS 通知トーストの個別ぼかしは今後対応予定）</p>
      <label className="block">
        <span className="label">機密ウィンドウキーワード</span>
        <input className="field" aria-describedby={hint} value={draft ?? config.sensitive_window_keywords.join(", ")}
          onChange={(e) => {
            setDraft(e.target.value);
            update({ sensitive_window_keywords: e.target.value.split(/[,，]/) });
          }}
          onBlur={() => setDraft(undefined)} />
      </label>
      <p id={hint} className="text-xs text-muted">カンマ区切りで最大32件、各64文字まで。空欄でタイトル判定を解除します。</p>
      <Slider label="ぼかし強度" min={4} max={48} value={config.blur_strength}
        display={String(config.blur_strength)} onChange={(blur_strength) => update({ blur_strength })} />
    </div>
  );
}

function Director() {
  const zoom = useStudio((s) => s.project.smart_zoom ?? defaults.smart_zoom);
  const hud = useStudio((s) => s.project.keystroke_overlay ?? defaults.keystroke_overlay);
  const auto = useStudio((s) => s.project.auto_highlight ?? defaults.auto_highlight);
  const locked = useStudio((s) => !s.api.updateDirector && (isOnAir(s.output) || s.studioMode.enabled || s.pending.studio));
  const busy = useStudio((s) => s.pending.project);
  const { updateSmartZoom, updateKeystrokeOverlay, updateAutoHighlight } = useStudio.getState();
  const guard = useStudio((s) => s.project.privacy_guard ?? defaults.privacy_guard);
  const privacyMasked = useStudio((s) => s.osMonitorStatus?.privacyMasked);
  const matchedKeyword = useStudio((s) => s.osMonitorStatus?.matchedKeyword);
  const monitorRunning = useStudio((s) => s.osMonitorStatus?.running);
  const monitorSupported = useStudio((s) => s.osMonitorStatus?.supported);
  const count = [zoom, hud, auto, guard].filter((c) => c.enabled).length;
  return (
    <div className="p-3">
      <Disclosure title="解説・AI ディレクター" unmountOnClose
        status={<StatusPill tone={count ? "on" : "idle"}>{count ? `${count} 件 ON` : "OFF"}</StatusPill>}
        notice={privacyMasked ? (
          <p key="privacy-mask" role="alert" className="mx-2 mb-2 rounded-md border border-warn/40 bg-warn/10 px-2 py-1.5 text-xs font-semibold text-warn [overflow-wrap:anywhere]">
            自動プライバシー保護が発動中（キーワード: {matchedKeyword ?? "非表示"}）
          </p>
        ) : guard.enabled && (!monitorRunning || !monitorSupported) ? (
          <p key="privacy-inactive" role="status" className="px-2 pb-2 text-xs text-warn">
            {monitorSupported === false ? "この環境では OS 監視の自動検出に対応していません。" : "OS 監視は稼働していません。"}
            自動ぼかしは無効です。
          </p>
        ) : null}>
        {locked && <p className="mb-2 text-warn">出力とスタジオモードを停止すると変更できます。</p>}
        <fieldset disabled={busy || locked}
          className="min-w-0 space-y-2 disabled:opacity-60 pointer-coarse:[&_button]:min-h-11 pointer-coarse:[&_input]:min-h-11">
          <label className="flex min-h-8 items-center gap-2 font-medium pointer-coarse:min-h-11">
            <input type="checkbox" checked={zoom.enabled}
              onChange={(e) => updateSmartZoom({ enabled: e.target.checked })} />
            スマートズーム
          </label>
          <p className="text-xs text-muted">OS 監視中はクリックした位置にズームし、3.5 秒後に元の表示へ滑らかに戻ります。</p>
          <Slider label="倍率" min={1} max={3} step={0.1} value={zoom.scale}
            display={`${zoom.scale.toFixed(1)}×`} onChange={(scale) => updateSmartZoom({ scale })} />
          <div className="grid grid-cols-2 gap-3">
            {(["focus_x", "focus_y"] as const).map((axis) => (
              <Slider key={axis} label={axis === "focus_x" ? "フォーカス X" : "フォーカス Y"}
                min={0} max={1} step={0.01} value={zoom[axis]} display={`${Math.round(zoom[axis] * 100)}%`}
                onChange={(value) => updateSmartZoom({ [axis]: value })} />
            ))}
          </div>
          <label className="flex min-h-8 items-center gap-2 border-t border-line pt-2 font-medium pointer-coarse:min-h-11">
            <input type="checkbox" checked={hud.enabled}
              onChange={(e) => updateKeystrokeOverlay({ enabled: e.target.checked })} />
            キーストローク表示 HUD
          </label>
          <p className="text-xs text-muted">入力欄以外で押したキーを映像に表示します。</p>
          <Segmented label="HUD 配置" value={hud.position} onChange={(position) => updateKeystrokeOverlay({ position })}
            options={[{ value: "bottom_left", label: "左下" }, { value: "bottom_center", label: "中央下" },
              { value: "bottom_right", label: "右下" }]} />
          <label className="flex min-h-8 items-center gap-2 border-t border-line pt-2 font-medium pointer-coarse:min-h-11">
            <input type="checkbox" checked={auto.enabled}
              onChange={(e) => updateAutoHighlight({ enabled: e.target.checked })} />
            自動ハイライト検知
          </label>
          <p className="text-xs text-muted">録画・配信・リプレイ中にどちらかの閾値に達するとマーカーを追加します。検知間隔は最低 {auto.cooldown_sec} 秒です。</p>
          <div className="grid grid-cols-2 gap-2">
            <NumberField label="音声ピーク (dB)" min={-30} max={0} value={auto.audio_peak_db}
              onCommit={(audio_peak_db) => updateAutoHighlight({ audio_peak_db })} />
            <NumberField label="チャット急増 (件/分)" min={1} max={300} value={auto.chat_rate_per_min}
              onCommit={(chat_rate_per_min) => updateAutoHighlight({ chat_rate_per_min })} />
          </div>
          <PrivacyGuard />
        </fieldset>
        <OsMonitor />
      </Disclosure>
    </div>
  );
}

const QUICK_PADS = [
  ["chime", "チャイム"], ["applause", "拍手"],
  ["drumroll", "ドラムロール"], ["alert", "警告音"],
] as const;

function Soundboard() {
  const { slides, soundboard: pads = [], macros = [] } = useStudio((s) => s.project);
  const current = useStudio((s) => s.currentSlideId);
  const busy = useStudio((s) => s.pending.project);
  const [adding, setAdding] = useState(false);
  const [running, setRunning] = useState("");
  const [name, setName] = useState("");
  const [slide, setSlide] = useState("");
  const [sound, setSound] = useState("");
  const [result, setResult] = useState("");
  const slideId = slides.some((s) => s.id === slide) ? slide : current;
  const padId = pads.some((p) => p.id === sound) ? sound : pads[0]?.id;
  const actions = useStudio.getState();
  const missing = QUICK_PADS.filter(([type]) => !pads.some((p) => p.kind.type === type));
  const addPads = async () => {
    setAdding(true);
    try {
      for (const [type, label] of missing) {
        const id = `pad-${type}`;
        await actions.upsertSoundPad({
          id: pads.some((p) => p.id === id) ? makeId("pad") : id,
          name: label, kind: { type }, gain_db: 0,
          routing: { monitor: true, stream: true, record: true },
        });
      }
    } finally {
      setAdding(false);
    }
  };
  const addMacro = async (event: FormEvent) => {
    event.preventDefault();
    if (!name.trim() || !slideId || !padId || macros.length >= 32) return;
    const id = makeId("macro");
    await actions.upsertStudioMacro({
      id, name: name.trim(),
      steps: [{ type: "switch_slide", slide_id: slideId }, { type: "play_sound", pad_id: padId }],
    });
    if (useStudio.getState().project.macros?.some((m) => m.id === id)) setName("");
  };
  const run = async (id: string, label: string) => {
    setRunning(id);
    setResult(`${label} を実行中`);
    const count = await actions.runStudioMacro(id);
    setResult(count === undefined ? `${label} を中断しました` : `${label} を実行しました（${count} ステップ）`);
    setRunning("");
  };

  return (
    <section aria-label="サウンド＆マクロ" className="px-3 pb-3">
      <Disclosure title="サウンド＆マクロ"
        status={<StatusPill tone={pads.length || macros.length ? "on" : "idle"}>{`${pads.length} 音 / ${macros.length} 件`}</StatusPill>}>
        <fieldset disabled={busy} className="min-w-0 space-y-2 pointer-coarse:[&_button]:min-h-11">
          <h3 className="heading">サウンドボード</h3>
          {missing.length > 0 && (
            <button type="button" className="btn w-full" onClick={addPads}
              disabled={adding || pads.length + missing.length > 32}>
              <Plus size={14} aria-hidden="true" />クイックセットを追加（{missing.length} 音）
            </button>
          )}
          {pads.length === 0 && <p className="text-xs text-muted">チャイム、拍手、ドラムロール、警告音を追加できます。</p>}
          {pads.map((pad) => (
            <div className="flex items-center gap-2" key={pad.id}>
              <button type="button" className="btn min-w-0 flex-1 justify-start" aria-label={`${pad.name} を再生`}
                onClick={() => void actions.playSoundPad(pad.id)}>
                <Play size={14} aria-hidden="true" /><span className="truncate">{pad.name}</span>
              </button>
              <button type="button" className="btn btn-icon btn-quiet" aria-label={`${pad.name} を削除`}
                onClick={() => void actions.removeSoundPad(pad.id)}><Trash2 size={14} aria-hidden="true" /></button>
            </div>
          ))}
          <h3 className="heading border-t border-line pt-2">演出マクロ</h3>
          {macros.map((item) => {
            const broken = item.steps.some((step) =>
              (step.type === "play_sound" && !pads.some((p) => p.id === step.pad_id)) ||
              (step.type === "switch_slide" && !slides.some((s) => s.id === step.slide_id)));
            return (
              <div className="flex items-center gap-2" key={item.id}>
                <div className="min-w-0 flex-1">
                  <p className="truncate">{item.name}</p>
                  {broken && <p className="text-xs text-warn">スライドまたは効果音がありません</p>}
                </div>
                <button type="button" className="btn btn-primary" disabled={!!running || broken}
                  aria-label={`${item.name} を実行`} onClick={() => void run(item.id, item.name)}>
                  {running === item.id ? "実行中" : "実行"}
                </button>
                <button type="button" className="btn btn-icon btn-quiet" aria-label={`${item.name} を削除`}
                  onClick={() => void actions.removeStudioMacro(item.id)}><Trash2 size={14} aria-hidden="true" /></button>
              </div>
            );
          })}
          <p role="status" className="text-xs text-muted empty:hidden">{result}</p>
          <form className="space-y-2" onSubmit={addMacro}>
            <input className="field" placeholder="マクロ名" aria-label="マクロ名" value={name}
              onChange={(e) => setName(e.target.value)} />
            <label className="block text-xs text-muted">切替先スライド
              <select className="field" value={slideId} onChange={(e) => setSlide(e.target.value)}>
                {slides.map((s) => <option key={s.id} value={s.id}>{s.name}</option>)}
              </select>
            </label>
            <label className="block text-xs text-muted">効果音
              <select className="field" disabled={!pads.length} value={padId ?? ""} onChange={(e) => setSound(e.target.value)}>
                {!pads.length && <option value="">先に効果音を追加してください</option>}
                {pads.map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
              </select>
            </label>
            <button type="submit" className="btn w-full" disabled={!name.trim() || !slideId || !padId || macros.length >= 32}>
              <Plus size={14} aria-hidden="true" />マクロを追加
            </button>
          </form>
        </fieldset>
      </Disclosure>
    </section>
  );
}

const filters = ["すべて", "配信・字幕", "演出・クリップ", "コラボ・保護"] as const;

export function Cockpit() {
  const [filter, setFilter] = useState<typeof filters[number]>("すべて");
  const all = filter === "すべて";
  const effects = all || filter === "演出・クリップ";
  return (
    <div>
      <div className="sticky top-0 z-10 border-b border-line bg-panel p-2 text-xs [&_.seg]:flex [&_.seg]:flex-wrap [&_.seg>button]:grow [&_.seg>button]:px-1 pointer-coarse:[&_.seg>button]:min-h-11">
        <Segmented label="コックピットの絞り込み" value={filter}
          options={filters.map((label) => ({ label, value: label }))} onChange={setFilter} />
      </div>
      {/* 入力中の字幕や開閉状態を絞り込み中も維持する。 */}
      <div hidden={!all && filter !== "コラボ・保護"}>
        <GuestList />
        <Director />
      </div>
      <div hidden={!effects}><Soundboard /></div>
      <div hidden={!all && filter !== "配信・字幕"}>
        <Comments />
        <SubtitleForm />
        <Topics />
      </div>
      <div hidden={!effects}><Highlights /></div>
    </div>
  );
}
