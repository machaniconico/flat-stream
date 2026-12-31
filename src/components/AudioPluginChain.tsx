import { AudioPluginEditor } from "./AudioPluginEditor";
import { ArrowDown, ArrowUp, Plus, RefreshCw, Trash2 } from "lucide-react";
import { memo, useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { AudioPluginCatalog, AudioSourceConfig, DiscoveredAudioPlugin } from "../lib/types";
import { makeId, useStudio } from "../store/studio";
import { Disclosure } from "./ui";

function choices(plugins: DiscoveredAudioPlugin[]) {
  const labels = plugins.map((p) => `${p.name} (${p.format.toUpperCase()})`);
  const counts = new Map<string, number>();
  for (const label of labels) counts.set(label, (counts.get(label) ?? 0) + 1);
  return plugins.map((plugin, i) => {
    const label = labels[i]!;
    return { plugin, label: counts.get(label) === 1 ? label : `${label} \u2014 ${plugin.pluginId}` };
  });
}

type Phase = "loading" | "scanning" | "ready" | "error";

export function usePluginCatalog() {
  const api = useStudio((s) => s.api);
  const [state, setState] = useState<{ api: typeof api; phase: Phase; catalog?: AudioPluginCatalog }>({
    api, phase: "loading",
  });
  const mounted = useRef(false);
  const active = useRef<{ api: typeof api } | null>(null);
  const request = useCallback(async (manual: boolean) => {
    if (active.current?.api === api || api !== useStudio.getState().api) return;
    const token = { api };
    active.current = token;
    setState((prev) => manual ? { ...prev, phase: "scanning" } : { api, phase: "loading" });
    const current = () => mounted.current && active.current === token && api === useStudio.getState().api;
    try {
      const catalog = await (manual ? api.scanAudioPlugins() : api.getDiscoveredAudioPlugins());
      if (current()) setState({ api, catalog, phase: "ready" });
    } catch {
      if (current()) setState((prev) => ({ ...prev, phase: "error" }));
    } finally {
      if (active.current === token) active.current = null;
    }
  }, [api]);

  useEffect(() => {
    mounted.current = true;
    void request(false);
    return () => { mounted.current = false; };
  }, [request]);

  const catalog = state.api === api ? state.catalog : undefined;
  const phase = state.api === api ? state.phase : "loading";
  const options = useMemo(() => choices(catalog?.plugins ?? []), [catalog]);
  const unavailable = api.backend === "browser" || catalog?.available === false;
  const pending = phase === "loading" || phase === "scanning";
  return useMemo(() => ({
    api, options, phase, catalog, pending, unavailable,
    rescan() {
      if (!unavailable && !pending) void request(true);
    },
  }), [api, options, phase, catalog, pending, unavailable, request]);
}

export type Discovery = ReturnType<typeof usePluginCatalog>;

function status({ phase, unavailable, catalog, options }: Discovery) {
  if (phase === "loading") return "プラグイン一覧を読み込み中";
  if (phase === "scanning") return "プラグインをスキャン中";
  if (unavailable) return "この環境ではプラグインを検出できません";
  if (!catalog?.scanned) return "プラグインはまだスキャンされていません";
  return options.length ? `プラグインを ${options.length} 件検出` : "プラグインが見つかりません";
}

export function PluginPanel({ discovery }: { discovery: Discovery }) {
  const { phase, options, catalog, unavailable, rescan } = discovery;
  return (
    <section aria-label="オーディオプラグイン" className="space-y-2 border-t border-line pt-2 text-xs">
      <div className="flex flex-wrap items-center justify-between gap-1">
        <h3 className="heading">オーディオプラグイン</h3>
        <button type="button" className="btn btn-quiet !px-2 aria-disabled:opacity-60"
          disabled={unavailable || phase === "loading"} aria-disabled={phase === "scanning" || undefined}
          onClick={rescan}>
          <RefreshCw size={13} aria-hidden="true" />プラグインを再スキャン
        </button>
      </div>
      {phase === "error"
        ? <p role="alert" className="text-warn">プラグイン一覧を更新できませんでした</p>
        : <p role="status" className="text-muted">{status(discovery)}</p>}
      {catalog?.truncated && <p role="status" className="text-warn">スキャン上限に達しました</p>}
      {options.length > 0 && (
        <>
          <Disclosure title="検出したプラグイン" status={null}>
            <ul className="max-h-48 space-y-1 overflow-y-auto [overflow-wrap:anywhere]">
              {options.map(({ plugin, label }) => <li key={plugin.pluginId}>{label}</li>)}
            </ul>
          </Disclosure>
          <p className="leading-relaxed text-muted">検出したプラグインはチェーンに登録できます。ネイティブ処理は未対応です。</p>
        </>
      )}
    </section>
  );
}

type Action = "up" | "down" | "remove" | "toggle";

export const PluginChain = memo(function PluginChain({ source, discovery }: { source: AudioSourceConfig; discovery: Discovery }) {
  const { api, options, pending, unavailable } = discovery;
  const slots = source.plugin_chain ?? [];
  const title = useId();
  const heading = useRef<HTMLHeadingElement>(null);
  const picker = useRef<HTMLSelectElement>(null);
  const buttons = useRef(new Map<string, HTMLButtonElement>());
  const focus = useRef<string | null>(null);
  const [picked, setPicked] = useState("");
  const selected = options.find(({ plugin }) => plugin.pluginId === picked)?.plugin;
  const full = slots.length >= 8;
  const disabled = full || pending || unavailable || !options.length;

  useEffect(() => { if (!selected) setPicked(""); }, [selected]);
  useLayoutEffect(() => {
    if (focus.current === null) return;
    const button = buttons.current.get(focus.current);
    const target = button ?? (picker.current?.disabled ? heading.current : picker.current);
    target?.focus();
    focus.current = null;
  });

  function edit(action: Action | "add", id?: string) {
    const studio = useStudio.getState();
    const current = studio.project.audio_sources.find((s) => s.id === source.id);
    if (!current || studio.api !== api) return;
    const next = [...(current.plugin_chain ?? [])];
    if (action === "add") {
      if (disabled || !selected || next.length >= 8) return;
      let fresh = makeId("plugin");
      while (next.some((slot) => slot.id === fresh)) fresh = makeId("plugin");
      next.push({
        id: fresh, plugin_id: selected.pluginId, name: selected.name, format: selected.format,
        enabled: true, bypass_on_error: true,
      });
      setPicked("");
      focus.current = "";
    } else {
      const i = next.findIndex((slot) => slot.id === id);
      const slot = next[i];
      if (!slot) return;
      if (action === "toggle") {
        next[i] = { ...slot, enabled: !slot.enabled };
      } else if (action === "remove") {
        next.splice(i, 1);
        const neighbor = next[i] ?? next[i - 1];
        focus.current = neighbor ? `remove:${neighbor.id}` : "";
      } else {
        const j = i + (action === "up" ? -1 : 1);
        const neighbor = next[j];
        if (!neighbor) return;
        next[i] = neighbor;
        next[j] = slot;
        const direction = j === 0 ? "down" : j === next.length - 1 ? "up" : action;
        focus.current = `${direction}:${id}`;
      }
    }
    studio.patchAudio(source.id, { plugin_chain: next });
  }

  function buttonRef(key: string) {
    return (node: HTMLButtonElement | null) => {
      if (node) buttons.current.set(key, node);
      else buttons.current.delete(key);
    };
  }

  return (
    <section aria-labelledby={title} className="mt-3 min-w-0 space-y-2 border-t border-line pt-2 text-xs">
      <h4 id={title} ref={heading} tabIndex={-1} className="font-medium [overflow-wrap:anywhere]">
        {source.name} の DSP プラグインチェーン
      </h4>
      <div className="flex flex-wrap gap-2">
        <select ref={picker} aria-label="追加するプラグイン" className="field min-w-0 flex-[1_1_9rem]"
          disabled={disabled} value={selected?.pluginId ?? ""} onChange={(e) => setPicked(e.target.value)}>
          <option value="">プラグインを選択</option>
          {options.map(({ plugin, label }) => <option key={plugin.pluginId} value={plugin.pluginId}>{label}</option>)}
        </select>
        <button type="button" className="btn" aria-label="プラグインを追加"
          disabled={disabled || !selected} onClick={() => edit("add")}>
          <Plus size={14} aria-hidden="true" />追加
        </button>
      </div>
      {full && <p role="status" className="text-warn">最大 8 件</p>}
      {!slots.length ? <p className="text-muted">チェーンは空です</p> : (
        <ol className="divide-y divide-line">
          {slots.map((slot, i) => {
            const label = `${slot.name} (${i + 1})`;
            return (
              <li key={slot.id} className="flex flex-wrap items-center gap-2 py-1">
                <label className="flex min-h-8 min-w-0 flex-[1_1_8rem] items-center gap-2">
                  <span className="num text-muted">{i + 1}</span>
                  <input type="checkbox" checked={slot.enabled} aria-label={`${label} を有効にする`}
                    onChange={() => edit("toggle", slot.id)} />
                  <span className="[overflow-wrap:anywhere]">{slot.name} <span className="text-muted">{slot.format.toUpperCase()}</span></span>
                </label>
                <div className="ml-auto flex gap-1">
                  <button ref={buttonRef(`up:${slot.id}`)} type="button" className="btn btn-icon btn-quiet"
                    aria-label={`${label} を上へ移動`} disabled={i === 0} onClick={() => edit("up", slot.id)}>
                    <ArrowUp size={15} aria-hidden="true" />
                  </button>
                  <button ref={buttonRef(`down:${slot.id}`)} type="button" className="btn btn-icon btn-quiet"
                    aria-label={`${label} を下へ移動`} disabled={i === slots.length - 1} onClick={() => edit("down", slot.id)}>
                    <ArrowDown size={15} aria-hidden="true" />
                  </button>
                  <button ref={buttonRef(`remove:${slot.id}`)} type="button" className="btn btn-icon btn-quiet"
                    aria-label={`${label} を削除`} onClick={() => edit("remove", slot.id)}>
                    <Trash2 size={14} aria-hidden="true" />
                  </button>
                </div>
                <AudioPluginEditor sourceId={source.id} slot={slot} label={label} />
              </li>
            );
          })}
        </ol>
      )}
    </section>
  );
});
