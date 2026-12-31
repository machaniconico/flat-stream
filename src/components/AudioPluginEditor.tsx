import { useEffect, useId, useRef, useState, type RefObject } from "react";
import { pluginInstance, validParam } from "../lib/audioPlugins";
import type {
  AudioPluginEditorMode as Mode, AudioPluginEditorState as Editor,
  AudioPluginParamDescriptor as Param, AudioPluginSlot,
} from "../lib/types";
import { flushWrites, getProjectEpoch, useStudio } from "../store/studio";
import { Disclosure } from "./ui";

export interface AudioPluginEditorProps {
  sourceId: string;
  slot: AudioPluginSlot;
  label: string;
}

const editorText = {
  closed: "クローズ", floating: "フローティング表示中", embedded: "埋め込み表示中",
  unsupported: "ネイティブエディタ未対応", unavailable: "プラグインホストを利用できません",
};

function checkedEditor(editor: Editor) {
  // IPC replies are untyped; `hasOwn` below would coerce a non-string state.
  if (editor == null || typeof editor !== "object" || typeof editor.state !== "string") throw new Error();
  const keys = Object.keys(editor).length;
  if (editor.state === "floating" || editor.state === "embedded") {
    if (keys === 3 && Number.isInteger(editor.width) && editor.width >= 160 && editor.width <= 4096 &&
      Number.isInteger(editor.height) && editor.height >= 120 && editor.height <= 2160) return editor.state;
  } else if (keys === 1 && Object.hasOwn(editorText, editor.state)) return editor.state;
  throw new Error();
}

const apiIds = new WeakMap<object, number>();
let apiSequence = 0;

export function AudioPluginEditor(props: AudioPluginEditorProps): React.JSX.Element {
  const epoch = useStudio(getProjectEpoch);
  const api = useStudio((s) => s.api);
  if (!apiIds.has(api)) apiIds.set(api, ++apiSequence);
  const { sourceId, slot } = props;
  return <SlotEditor key={`${apiIds.get(api)}:${epoch}:${sourceId}:${pluginInstance(slot)}:${slot.enabled}`} {...props} />;
}

function SlotEditor(props: AudioPluginEditorProps) {
  const trigger = useRef<HTMLButtonElement>(null);
  const [mode, setMode] = useState<Mode>("floating");
  const pending = useRef<Promise<void> | null>(null);
  return (
    <div className="plugin-editor min-w-0 basis-full [overflow-wrap:anywhere]">
      <Disclosure title="エディタとパラメータ" status={null} accessibleName={`${props.label} のエディタとパラメータ`}
        triggerRef={trigger} unmountOnClose>
        <Inspector {...props} trigger={trigger} mode={mode} setMode={setMode} pending={pending} />
      </Disclosure>
    </div>
  );
}

type PanelProps = AudioPluginEditorProps & {
  trigger: RefObject<HTMLButtonElement | null>;
  pending: RefObject<Promise<void> | null>;
  mode: Mode;
  setMode(mode: Mode): void;
};

function Inspector({ sourceId, slot, trigger, pending, mode, setMode }: PanelProps) {
  const api = useStudio((s) => s.api);
  const slotId = slot.id;
  const inactive = !slot.enabled ? "プラグインは無効です" :
    api.backend === "browser" ? "この環境ではプラグインを操作できません" : "";
  const [editor, setEditor] = useState<Editor["state"]>();
  const [editorError, setEditorError] = useState<"load" | "action">();
  const [params, setParams] = useState<Param[]>([]);
  const [phase, setPhase] = useState<"loading" | "ready" | "failed" | "unavailable">("loading");
  const [drafts, setDrafts] = useState(new Map<string, number>());
  const [saveError, setSaveError] = useState<string>();
  const [busy, setBusy] = useState<string>();
  const [focused, setFocused] = useState<string>();
  const retryEditor = useRef<() => void>(() => {});
  const retryParams = useRef<() => void>(() => {});
  const [invalid, setInvalid] = useState<string>();
  const version = useRef(0);
  const panel = useRef<HTMLDivElement>(null);
  const errorId = useId();
  const open = editor === "embedded" || editor === "floating";
  const supported = open || editor === "closed";
  const updating = busy === "editor";

  function restoreFocus(selector: string) {
    const active = document.activeElement;
    if (active && panel.current?.contains(active) && active.matches(selector)) trigger.current?.focus();
  }

  useEffect(() => {
    if (inactive) return;
    let disposed = false;
    let timer: ReturnType<typeof setTimeout>;
    let loadingEditor = false;
    let paramVersion = 0;
    let paramsUnavailable = false;
    let previous: Editor["state"] | undefined;
    const epoch = getProjectEpoch();
    const current = () => !disposed && epoch === getProjectEpoch() && api === useStudio.getState().api;

    // The host answers for the previous plugin until queued writes reach it.
    // Work queued during the wait counts too, so repeat until nothing is left.
    async function settle() {
      let writes: Promise<unknown>;
      do {
        await pending.current;
        if (!current()) return;
        writes = flushWrites();
        await writes;
      } while (current() && (pending.current || writes !== flushWrites()));
    }

    async function loadParams(quiet = false) {
      const ticket = ++paramVersion;
      paramsUnavailable = false;
      if (!quiet) setPhase("loading");
      await settle();
      if (!current() || ticket !== paramVersion) return;
      try {
        const rows = await api.getAudioPluginParams(sourceId, slotId);
        if (!current() || ticket !== paramVersion) return;
        if (!Array.isArray(rows) || rows.length > 128 ||
          !rows.every((row, i) => validParam(row) && (!i || rows[i - 1]!.id < row.id))) throw new Error();
        setParams(rows);
        setPhase("ready");
      } catch (error) {
        if (!current() || ticket !== paramVersion) return;
        paramsUnavailable = (error instanceof Error ? error.message : error) === "Audio plugin host unavailable";
        setPhase(paramsUnavailable ? "unavailable" : "failed");
      }
    }

    async function read(initial: boolean) {
      if (loadingEditor) return;
      loadingEditor = true;
      // Defer the first dispatch through StrictMode's mount/cleanup cycle.
      await settle();
      if (!current()) return;
      const ticket = version.current;
      let refresh = initial;
      let quiet = false;
      try {
        const state = checkedEditor(await api.getAudioPluginEditorState(sourceId, slotId));
        if (!current()) return;
        if (ticket === version.current) {
          if (state === "unavailable" || state === "unsupported") restoreFocus("[data-editor]");
          if (state === "unavailable" && previous && previous !== "unavailable") {
            restoreFocus("input, [data-param]");
            paramVersion++;
            setPhase("unavailable");
            setSaveError(undefined);
            setInvalid(undefined);
            setDrafts(new Map());
          }
          if (previous === "unavailable" && state !== "unavailable") refresh = true;
          else if (paramsUnavailable && state !== "unavailable") {
            // The host may recover without the editor ever reporting it as
            // unavailable. Retry once per poll, keeping the message steady.
            refresh = quiet = true;
          }
          previous = state;
          setEditor(state);
          if (state === "floating" || state === "embedded") {
            restoreFocus("select");
            setMode(state);
          }
          setEditorError((old) => old === "load" ? undefined : old);
        }
      } catch (error) {
        if (!current()) return;
        const reason = error instanceof Error ? error.message : error;
        if (ticket === version.current && (initial || reason !== "Audio plugin control busy")) {
          restoreFocus("[data-editor]");
          setEditorError("load");
        }
      }
      loadingEditor = false;
      timer = setTimeout(() => void read(false), 250);
      if (refresh) void loadParams(quiet);
    }
    retryEditor.current = () => {
      if (loadingEditor) return;
      clearTimeout(timer);
      void read(false);
    };
    retryParams.current = () => void loadParams();
    void read(true);
    return () => { disposed = true; version.current++; clearTimeout(timer); };
  }, [api, sourceId, slotId, inactive, pending, setMode]);

  function mutate(action: string, run: (current: () => boolean) => Promise<void>) {
    if (pending.current || inactive) return;
    const ticket = ++version.current;
    const epoch = getProjectEpoch();
    const current = () => version.current === ticket && api === useStudio.getState().api && epoch === getProjectEpoch();
    setBusy(action);
    pending.current = run(current).finally(() => {
      pending.current = null;
      if (current()) setBusy(undefined);
    });
  }

  function toggle() {
    if (!supported || editorError === "load") return;
    mutate("editor", async (current) => {
      setEditorError(undefined);
      try {
        const state = checkedEditor(await (open ? api.closeAudioPluginEditor(sourceId, slotId)
          : api.openAudioPluginEditor(sourceId, slotId, mode)));
        if (state !== (open ? "closed" : mode)) throw new Error();
        if (current()) setEditor(state);
      } catch {
        if (current()) setEditorError("action");
      }
    });
  }

  function save(param: Param, reset: boolean) {
    const value = reset ? param.default_value : drafts.get(param.id);
    if (value === undefined || (!reset && (value === param.value || invalid === param.id))) return;
    mutate(`${reset ? "reset" : "apply"}:${param.id}`, async (current) => {
      setSaveError(undefined);
      setInvalid(undefined);
      try {
        const snapshot = await useStudio.getState().setAudioPluginParam(sourceId, slotId, param.id, value);
        if (current() && snapshot) setParams((rows) => rows.map((p) => p.id === param.id ? snapshot.param : p));
      } catch {
        if (current()) setSaveError(param.id);
      } finally {
        if (current()) setDrafts((old) => {
          const next = new Map(old);
          next.delete(param.id);
          return next;
        });
      }
    });
  }

  const retryButton = (request: RefObject<() => void>) => <button type="button" className="btn" disabled={!!busy}
    onClick={() => { trigger.current?.focus(); request.current(); }}>再試行</button>;
  const locked = !supported || editorError === "load";
  return (
    <div ref={panel} className="space-y-2">
      <div className="flex flex-wrap items-end gap-2">
        <label className="min-w-0 flex-[1_1_9rem] space-y-1">
          <span>エディタ表示モード</span>
          <select className="field" data-editor value={mode} disabled={locked || open || !!busy}
            onChange={(e) => setMode(e.target.value as Mode)}>
            <option value="floating">フローティング</option>
            <option value="embedded">埋め込み</option>
          </select>
        </label>
        <button type="button" className="btn" data-editor onClick={toggle}
          disabled={locked || (!!busy && !updating)} aria-disabled={updating || undefined}>
          {open ? "エディタを閉じる" : "エディタを開く"}
        </button>
      </div>
      <p role="status">{inactive || (updating ? "エディタを更新中" : editor ? editorText[editor] :
        !editorError && "エディタの状態を読み込み中")}</p>
      {open && <p className="text-muted">エディタ表示はシミュレーションです</p>}
      {editorError && <div role="alert" className="text-warn">エディタを更新できませんでした
        {editorError === "load" && retryButton(retryEditor)}</div>}
      {!inactive && <div className="space-y-2 border-t border-line pt-2">
        <p role="status">{busy && !updating ? "パラメータを保存中" :
          phase === "loading" ? "パラメータを読み込み中" : phase === "unavailable" ? editorText.unavailable :
          phase === "ready" && !params.length ? "編集できるパラメータがありません" : null}</p>
        {phase === "failed" && <div role="alert" className="text-warn">パラメータを読み込めませんでした {retryButton(retryParams)}</div>}
        {phase === "ready" && params.map((param) => {
          const { id, name, min, max, unit } = param;
          const value = drafts.get(id) ?? param.value;
          const text = unit ? `${value} ${unit}` : String(value);
          const applying = busy === `apply:${id}`;
          const resetting = busy === `reset:${id}`;
          const unchanged = value === param.value || invalid === id;
          return (
            <div key={id} className="space-y-1">
              <label className="block">
                <span className="flex flex-wrap justify-between gap-1">{name}
                  <span className="num" aria-hidden="true">{text}</span>
                </span>
                <input type="range" className="w-full min-w-0" min={min} max={max} step="any"
                  value={value} aria-valuetext={text} disabled={!!busy}
                  aria-invalid={invalid === id || undefined}
                  aria-describedby={invalid === id ? `${errorId}-invalid` : saveError === id ? errorId : undefined}
                  onChange={(e) => {
                    const next = e.currentTarget.valueAsNumber;
                    if (!Number.isFinite(next) || next < min || next > max) {
                      setInvalid(id);
                      return;
                    }
                    setInvalid(undefined);
                    setDrafts((old) => new Map(old).set(id, next));
                  }} />
              </label>
              <div className="flex flex-wrap gap-2">
                <button type="button" data-param className="btn" aria-label={`${name} を適用`}
                  disabled={busy ? !applying : unchanged && focused !== id}
                  aria-disabled={applying || unchanged || undefined}
                  onFocus={() => setFocused(id)} onBlur={() => setFocused(undefined)}
                  onClick={() => save(param, false)}>適用</button>
                <button type="button" data-param className="btn btn-quiet" aria-label={`${name} を既定値に戻す`}
                  disabled={!!busy && !resetting} aria-disabled={resetting || undefined}
                  onClick={() => save(param, true)}>既定値に戻す</button>
              </div>
              {invalid === id && <p id={`${errorId}-invalid`} role="alert" className="text-warn">パラメータの値が範囲外です</p>}
              {saveError === id && <p id={errorId} role="alert" className="text-warn">パラメータを保存できませんでした</p>}
            </div>
          );
        })}
      </div>}
    </div>
  );
}
