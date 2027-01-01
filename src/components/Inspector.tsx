import { BrowserControls } from "./BrowserControls";
import { SubtitleStyleSelect } from "./SubtitleStyleSelect";
import type { StudioApi } from "../lib/studioApi";
import { GuestEditor } from "./Guest";
import { useEffect, useId, useRef, useState } from "react";
import { ArrowDown, ArrowUp, Plus, Trash2, Frame, MousePointerClick, ShieldCheck } from "lucide-react";
import { widgetElapsed, widgetLabels, filterDefaults, isPrivacyLayer, validBrowserUrl } from "../lib/scene";
import { colorGradePresets, type ColorGradePreset } from "../lib/types";
import type { Widget, WidgetKind, Layer, LayerFilter, LayerFilterKind, LayerKind, Transform } from "../lib/types";
import { currentSlide, makeId, useStudio } from "../store/studio";
import { NumberField, Slider } from "./ui";

const KIND_LABEL: Record<LayerKind["kind"], string> = {
  screen: "画面キャプチャ",
  window: "ウィンドウ",
  guest: "ゲストソース",
  camera: "カメラ",
  image: "画像",
  media: "メディア",
  browser: "ブラウザ",
  text: "テキスト",
  color_card: "カラーカード",
  widget: "ウィジェット",
  comment_pin: "コメントピン",
  subtitle_overlay: "字幕",
};

const hexColor = (value: string) => (/^#[0-9a-f]{6}$/i.test(value) ? value : "#000000");

function ColorInput({ label = "色", value, onChange }: { label?: string; value: string; onChange: (value: string) => void }) {
  return (
    <label className="flex items-center gap-2">
      <span className="label !mb-0">{label}</span>
      <input
        type="color"
        aria-label={label}
        value={hexColor(value)}
        onChange={(event) => onChange(event.target.value)}
        className="h-7 w-10 cursor-pointer rounded-md border border-line bg-obsidian"
      />
      <span className="num text-[11px] text-muted">{value}</span>
    </label>
  );
}

type VideoKind = Extract<LayerKind, { kind: "screen" | "camera" | "window" }>;

function VideoPicker({ kind, onChange }: { kind: VideoKind; onChange: (value: VideoKind) => void }) {
  const targets = useStudio((s) => s.videoTargets).filter((target) => target.kind === kind.kind);
  const scanning = useStudio((s) => s.pending.videoTargets);
  const value = kind.kind === "camera" ? kind.device_id : kind.source_id;
  const selected = targets.find((target) => target.sourceSpec === value);
  const change = (spec: string) => {
    if (kind.kind === "camera") onChange({ ...kind, device_id: spec });
    else if (kind.kind === "window") {
      const title = targets.find((target) => target.sourceSpec === spec)?.name ?? kind.title;
      onChange({ ...kind, source_id: spec, title });
    } else onChange({ ...kind, source_id: spec });
  };
  return (
    <div className="space-y-2">
      <div className="flex items-end gap-2">
        <label className="min-w-0 flex-1">
          <span className="label">ソース</span>
          <select className="field" value={value} onChange={(e) => change(e.target.value)}>
            {!selected && <option value={value}>{value ? "手動指定（未検出）" : "未指定"}</option>}
            {targets.map((target) => (
              <option key={target.id} value={target.sourceSpec}>
                {target.name}{target.ambiguous ? " (" + target.sourceSpec.replace(/^dshow:video=/, "") + ")" : ""}{target.width && target.height ? ` (${target.width}×${target.height})` : ""}
              </option>
            ))}
          </select>
        </label>
        <button type="button" className="btn flex-none" disabled={scanning}
          onClick={() => void useStudio.getState().refreshVideoTargets()}>
          {scanning ? "検出中…" : "再検出"}
        </button>
      </div>
      {!scanning && !targets.length && <p role="status" className="text-muted">未検出です。ID を直接入力できます。</p>}
      <label className="block">
        <span className="label">ソース ID</span>
        <input className="field" spellCheck={false} value={value} onChange={(e) => change(e.target.value)} />
      </label>
      {kind.kind === "window" && (
        <label className="block">
          <span className="label">ウィンドウタイトル</span>
          <input className="field" value={kind.title} onChange={(e) => onChange({ ...kind, title: e.target.value })} />
        </label>
      )}
    </div>
  );
}

function BrowserUrl({ url, onChange }: { url: string; onChange: (value: string) => void }) {
  const [draft, setDraft] = useState<string | null>(null);
  const errorId = useId();
  return (
    <div>
      <label className="block">
        <span className="label">URL</span>
        <input className="field" type="url" placeholder="https://" value={draft ?? url}
          aria-invalid={draft !== null} aria-describedby={draft !== null ? errorId : undefined}
          onKeyDown={(e) => { if (e.key === "Escape") setDraft(null); }}
          onChange={(e) => {
            const value = e.target.value;
            if (!validBrowserUrl(value)) return setDraft(value);
            setDraft(null);
            onChange(value);
          }} />
      </label>
      {draft !== null && (
        <p id={errorId} role="status" className="text-warn">http:// または https:// で始めてください。変更は未保存です。</p>
      )}
    </div>
  );
}

function WidgetEditor({ widget, change }: { widget: Widget; change: (next: Widget) => void }) {
  const reset = { running: false, started_at_ms: undefined, elapsed_ms: 0 };
  const colors = [
    ["accent_color", "アクセント色"], ["bg_color", "背景色"], ["text_color", "文字色"],
  ] as const;
  const switchType = (widget_kind: WidgetKind) => {
    const label = widget.label === widgetLabels[widget.widget_kind] ? widgetLabels[widget_kind] : widget.label;
    change({ ...widget, ...reset, widget_kind, label });
  };
  const toggle = () => {
    const now = Date.now();
    change(widget.running
      ? { ...widget, ...reset, elapsed_ms: widgetElapsed(widget, now) }
      : { ...widget, running: true, started_at_ms: now });
  };
  return (
    <div className="space-y-2">
      <label className="block">
        <span className="label">ウィジェットの種別</span>
        <select className="field" value={widget.widget_kind} onChange={(e) => switchType(e.target.value as WidgetKind)}>
          <option value="countdown">カウントダウン</option>
          <option value="stopwatch">ストップウォッチ</option>
          <option value="chat_alert">チャットアラート</option>
        </select>
      </label>
      <label className="block">
        <span className="label">見出しラベル</span>
        <input className="field" value={widget.label} onChange={(e) => change({ ...widget, label: e.target.value })} />
      </label>
      {widget.widget_kind === "countdown" && (
        <NumberField label="カウントダウン時間（秒）" min={1} max={86400} value={widget.duration_sec}
          onCommit={(value) => change({ ...widget, duration_sec: Math.round(value) })} />
      )}
      {widget.widget_kind === "chat_alert" ? (
        <p className="text-muted">最新のコメントを表示します。受信前の見本はプレビュー専用です。</p>
      ) : (
        <div className="flex gap-2">
          <button type="button" className="btn btn-primary flex-1 pointer-coarse:min-h-11" onClick={toggle}>
            {widget.running ? "一時停止" : "開始"}
          </button>
          <button type="button" className="btn flex-1 pointer-coarse:min-h-11"
            disabled={!widget.running && !widget.elapsed_ms} onClick={() => change({ ...widget, ...reset })}>
            リセット
          </button>
        </div>
      )}
      {colors.map(([key, label]) => (
        <ColorInput key={key} label={label}
          value={"#" + widget[key].slice(0, 3).map((v) => v.toString(16).padStart(2, "0")).join("")}
          onChange={(value) => {
            const rgb = parseInt(value.slice(1), 16);
            change({ ...widget, [key]: [rgb >> 16, (rgb >> 8) & 255, rgb & 255, widget[key][3]] });
          }} />
      ))}
    </div>
  );
}

const recommended = [
  "Yu Gothic", "Meiryo", "BIZ UDPGothic", "Noto Sans CJK JP", "Noto Sans JP", "MS Gothic",
  "Yu Mincho", "BIZ UDPMincho", "Noto Serif CJK JP", "Noto Serif JP", "MS Mincho",
  "Arial", "Segoe UI", "Calibri", "Georgia", "Times New Roman", "Consolas", "Verdana",
  "DejaVu Sans", "Liberation Sans", "Noto Sans", "Geist Variable", "Geist Mono Variable",
];
const fontLists = new WeakMap<StudioApi, Promise<string[]>>();

function FontSelector({ value, change }: { value?: string; change: (name?: string) => void }) {
  const api = useStudio((s) => s.api);
  const id = useId();
  const [requested, request] = useState(false);
  const [fonts, setFonts] = useState<string[] | null>();
  const load = api.backend === "tauri" || requested || fontLists.has(api);
  useEffect(() => {
    if (!load) return;
    let active = true;
    const result = fontLists.get(api) ?? api.listSystemFonts();
    fontLists.set(api, result);
    result.then((names) => { if (active) setFonts(names); }, () => {
      fontLists.delete(api);
      if (active) setFonts(null);
    });
    return () => { active = false; };
  }, [api, load]);
  const system = (fonts ?? []).filter((name) => !recommended.includes(name));
  const missing = value && fonts?.length && !fonts.some((name) => name.toLowerCase() === value.toLowerCase());
  const saved = value && !recommended.includes(value) && !system.includes(value);
  const option = (name: string) => <option key={name} value={name}>{name}</option>;
  const status = !load ? "" : fonts === undefined ? "フォントを読み込み中…"
    : fonts === null ? "フォント一覧を取得できませんでした。"
    : !fonts.length ? "システムフォントの一覧はありません。" : "";
  return (
    <div className="min-w-0 space-y-1">
      <label htmlFor={id} className="label">フォント</label>
      <select id={id} className="field max-w-full truncate" aria-describedby={id + "-status"}
        value={value ?? ""} onChange={(event) => change(event.target.value || undefined)}>
        <optgroup label="既定"><option value="">自動</option></optgroup>
        <optgroup label="おすすめ（和文・欧文）">{recommended.map(option)}</optgroup>
        <optgroup label="システムフォント">{system.map(option)}</optgroup>
        {saved && <optgroup label="保存済み">{option(value)}</optgroup>}
      </select>
      {!load && <button type="button" className="btn max-w-full !whitespace-normal" onClick={() => request(true)}>システムフォントを表示</button>}
      <p id={id + "-status"} role="status" className="text-[11px] text-muted">
        {status}{missing ? "一覧にない書体です。利用できない場合は別のフォントで表示します。"
          : value && "表示できない文字には代替フォントを使います。"}
      </p>
    </div>
  );
}

function KindEditor({ layer }: { layer: Layer }) {
  const comments = useStudio((s) => s.project.comments);
  const setKind = (kind: LayerKind) =>
    useStudio.getState().patchLayer(layer.id, (l) => ({ ...l, kind }));
  const { kind } = layer;

  switch (kind.kind) {
    case "widget":
      return <WidgetEditor widget={kind} change={setKind} />;
    case "guest":
      return <GuestEditor key={layer.id} guest={kind} change={setKind} />;
    case "screen":
    case "window":
    case "camera":
      return <VideoPicker kind={kind} onChange={setKind} />;
    case "media":
      return (
        <div className="space-y-2">
          <label className="block">
            <span className="label">ファイルパス</span>
            <input className="field" spellCheck={false} value={kind.path}
              onChange={(e) => setKind({ ...kind, path: e.target.value })} />
          </label>
          <div className="flex flex-wrap items-center gap-3">
            <button type="button" className="btn" onClick={() => setKind({ ...kind, playing: !kind.playing })}>
              {kind.playing ? "一時停止" : "再生"}
            </button>
            <label className="flex items-center gap-1">
              <input type="checkbox" checked={kind.looping} onChange={(e) => setKind({ ...kind, looping: e.target.checked })} />
              ループ
            </label>
            <label className="flex items-center gap-1">
              <input type="checkbox" checked={kind.muted} onChange={(e) => setKind({ ...kind, muted: e.target.checked })} />
              ミュート
            </label>
          </div>
          <Slider label="音量" min={0} max={200} value={Math.round(kind.volume * 100)}
            display={`${Math.round(kind.volume * 100)}%`} onChange={(value) => setKind({ ...kind, volume: value / 100 })} />
          <p className="text-muted">音量とミュートは設定のみ保存されます。</p>
        </div>
      );
    case "browser":
      return (
        <div className="space-y-2">
          <BrowserUrl url={kind.url} onChange={(url) => setKind({ ...kind, url })} />
          <div className="grid grid-cols-3 gap-2">
            <NumberField label="ページ幅" min={64} max={3840} value={kind.width}
              onCommit={(width) => setKind({ ...kind, width })} />
            <NumberField label="ページ高さ" min={64} max={3840} value={kind.height}
              onCommit={(height) => setKind({ ...kind, height })} />
            <NumberField label="FPS" min={1} max={60} value={kind.fps}
              onCommit={(fps) => setKind({ ...kind, fps })} />
          </div>
          <label className="block">
            <span className="label">カスタム CSS</span>
            <textarea className="field font-mono" rows={3} spellCheck={false}
              ref={node => { if (node && node.value !== kind.css) node.value = kind.css; }}
              onChange={(e) => setKind({ ...kind, css: e.target.value })} />
          </label>
          <label className="flex items-center gap-2">
            <input type="checkbox" checked={!!kind.local_html}
              onChange={e => setKind({ ...kind, local_html: e.currentTarget.checked })} />
            ローカル HTML を使用
          </label>
          <BrowserControls layerId={layer.id} source={kind} />
        </div>
      );
    case "image":
      return (
        <label className="block">
          <span className="label">画像パス</span>
          <input
            className="field"
            value={kind.path}
            onChange={(event) => setKind({ ...kind, path: event.target.value })}
          />
        </label>
      );
    case "text":
      return (
        <div className="space-y-2">
          <label className="block">
            <span className="label">テキスト</span>
            <textarea
              className="field"
              rows={2}
              value={kind.text}
              onChange={(event) => setKind({ ...kind, text: event.target.value })}
            />
          </label>
          <FontSelector value={kind.font_family} change={(font_family) => setKind({ ...kind, font_family })} />
          <div className="grid grid-cols-2 items-end gap-2">
            <NumberField
              label="文字サイズ"
              value={kind.font_size}
              min={1}
              max={1024}
              onCommit={(font_size) => setKind({ ...kind, font_size })}
            />
            <ColorInput value={kind.color} onChange={(color) => setKind({ ...kind, color })} />
          </div>
        </div>
      );
    case "color_card":
      return <ColorInput value={kind.color} onChange={(color) => setKind({ ...kind, color })} />;
    case "comment_pin":
      return (
        <label className="block">
          <span className="label">表示するコメント（ピン留め中のみ画面に出ます）</span>
          <select
            className="field"
            value={kind.comment_id}
            onChange={(event) => {
              const comment = comments.find((c) => c.id === event.target.value);
              if (!comment) return;
              const { id: comment_id, author, message } = comment;
              setKind({ kind: "comment_pin", comment_id, author, message });
            }}
          >
            {!comments.some((c) => c.id === kind.comment_id) && (
              <option value={kind.comment_id}>{kind.message}</option>
            )}
            {comments.map((c) => (
              <option key={c.id} value={c.id}>
                {c.author}: {c.message}
              </option>
            ))}
          </select>
        </label>
      );
    case "subtitle_overlay":
      return (
        <>
          <SubtitleStyleSelect />
          <label className="block">
            <span className="label">待機中の字幕（ライブ字幕が優先されます）</span>
            <textarea
              className="field"
              rows={2}
              value={kind.text}
              onChange={(event) => setKind({ ...kind, text: event.target.value })}
            />
          </label>
        </>
      );
  }
}

const gradeNames: Record<ColorGradePreset, string> = {
  sepia: "セピア", mono: "モノクロ", vintage: "ヴィンテージ", cinema: "シネマ", warm: "暖色", cool: "寒色",
};

const filterNames = {
  luma_key: "ルマキー",
  color_key: "カラーキー",
  color_grade: "カラーグレーディング",
  scroll: "スクロール",
  vignette: "ビネット",
  background_removal: "背景透過",
  chroma_key: "クロマキー",
  color_correction: "色調補正",
  sharpen: "シャープ",
  flip: "反転",
} satisfies Record<LayerFilterKind["type"], string>;

function FilterControls({ kind, change }: { kind: LayerFilterKind; change: (kind: LayerFilterKind) => void }) {
  const backend = useStudio((s) => s.capabilities?.backgroundRemoval);
  const slider = (label: string, value: number, onChange: (value: number) => void, min = 0, max = 1) => (
    <Slider label={label} value={value} min={min} max={max} step={0.01}
      display={value.toFixed(2)} onChange={onChange} />
  );
  switch (kind.type) {
    case "luma_key":
      return <>
        {slider("輝度の下限", kind.luma_min, (luma_min) => change({ ...kind, luma_min }), 0, kind.luma_max)}
        {slider("輝度の上限", kind.luma_max, (luma_max) => change({ ...kind, luma_max }), kind.luma_min)}
        {slider("下限の滑らかさ", kind.luma_min_smooth, (luma_min_smooth) => change({ ...kind, luma_min_smooth }))}
        {slider("上限の滑らかさ", kind.luma_max_smooth, (luma_max_smooth) => change({ ...kind, luma_max_smooth }))}
      </>;
    case "color_key": {
      const hex = "#" + kind.key_color.map((v) => v.toString(16).padStart(2, "0")).join("");
      return <>
        <ColorInput label="キー色" value={hex} onChange={(value) => {
          const rgb = parseInt(value.slice(1), 16);
          change({ ...kind, key_color: [rgb >> 16, (rgb >> 8) & 255, rgb & 255] });
        }} />
        {slider("類似度", kind.similarity, (similarity) => change({ ...kind, similarity }))}
        {slider("滑らかさ", kind.smoothness, (smoothness) => change({ ...kind, smoothness }))}
      </>;
    }
    case "color_grade":
      return <>
        <label className="block">
          <span className="label">色調プリセット</span>
          <select className="field" value={kind.preset}
            onChange={(e) => change({ ...kind, preset: e.target.value as ColorGradePreset })}>
            {colorGradePresets.map((p) => <option key={p} value={p}>{gradeNames[p]}</option>)}
          </select>
        </label>
        {slider("適用量", kind.intensity, (intensity) => change({ ...kind, intensity }))}
      </>;
    case "scroll":
      return <>
        {slider("水平オフセット", kind.offset_x, (offset_x) => change({ ...kind, offset_x }), -1)}
        {slider("垂直オフセット", kind.offset_y, (offset_y) => change({ ...kind, offset_y }), -1)}
      </>;
    case "vignette":
      return <>
        {slider("周辺減光", kind.strength, (strength) => change({ ...kind, strength }))}
        {slider("柔らかさ", kind.softness, (softness) => change({ ...kind, softness }))}
      </>;
    case "background_removal":
      return <>
        <label className="block">
          <span className="label">モード</span>
          <select className="field" value={kind.mode}
            onChange={(e) => change({ ...kind, mode: e.target.value as typeof kind.mode })}>
            <option value="transparent">透過</option>
            <option value="blur">ぼかし</option>
            <option value="color">単色</option>
          </select>
        </label>
        {slider("強度", kind.strength, (strength) => change({ ...kind, strength }))}
        {slider("エッジフェザー", kind.edge_feather, (edge_feather) => change({ ...kind, edge_feather }))}
        {slider("時間平滑化", kind.temporal_smoothing, (temporal_smoothing) => change({ ...kind, temporal_smoothing }), 0, 0.95)}
        {kind.mode === "blur" && slider("ぼかし量", kind.background_blur, (background_blur) => change({ ...kind, background_blur }))}
        {kind.mode === "color" && <ColorInput label="背景色" value={kind.background_color}
          onChange={(background_color) => change({ ...kind, background_color })} />}
        <p role="status" className="text-xs text-muted">
          {backend?.model ? backend.backend : "内蔵の簡易推定です。背景が単色に近い環境で使えます。"}
        </p>
      </>;
    case "chroma_key":
      return <>
        <ColorInput label="キー色" value={kind.key_color} onChange={(key_color) => change({ ...kind, key_color })} />
        {slider("類似度", kind.similarity, (similarity) => change({ ...kind, similarity }))}
        {slider("滑らかさ", kind.smoothness, (smoothness) => change({ ...kind, smoothness }))}
        {slider("色かぶり軽減", kind.spill, (spill) => change({ ...kind, spill }))}
      </>;
    case "color_correction":
      return <>
        {slider("明るさ", kind.brightness, (brightness) => change({ ...kind, brightness }), -1)}
        {slider("コントラスト", kind.contrast, (contrast) => change({ ...kind, contrast }), -1)}
        {slider("彩度", kind.saturation, (saturation) => change({ ...kind, saturation }), -1)}
        {slider("ガンマ", kind.gamma, (gamma) => change({ ...kind, gamma }), 0.1, 3)}
      </>;
    case "sharpen":
      return slider("強さ", kind.amount, (amount) => change({ ...kind, amount }), 0, 2);
    case "flip":
      return <div className="flex gap-4">
        {(["horizontal", "vertical"] as const).map((axis) => (
          <label key={axis} className="flex min-h-7 items-center gap-2">
            <input type="checkbox" checked={kind[axis]} onChange={(e) => change({ ...kind, [axis]: e.target.checked })} />
            {axis === "horizontal" ? "左右反転" : "上下反転"}
          </label>
        ))}
      </div>;
  }
}

function FilterEditor({ layer }: { layer: Layer }) {
  const filters = layer.filters ?? [];
  const save = (next: LayerFilter[]) => useStudio.getState().patchLayer(layer.id, (current) => {
    const updated = { ...current };
    if (next.length) updated.filters = next;
    else delete updated.filters;
    return updated;
  });
  const move = (index: number, to: number) => {
    const next = [...filters];
    next.splice(to, 0, ...next.splice(index, 1));
    save(next);
  };
  return (
    <section className="section space-y-2" aria-label="フィルタ">
      <h3 className="heading">フィルタ</h3>
      <div className="grid grid-cols-2 gap-2">
        {Object.values(filterDefaults).map((kind) => (
          <button key={kind.type} type="button" className={kind.type === "color_grade" || kind.type === "background_removal" ? "btn col-span-2" : "btn"}
            onClick={() => save([...filters, { id: makeId("filter"), enabled: true, kind: { ...kind } }])}>
            <Plus size={14} aria-hidden />{filterNames[kind.type]}
          </button>
        ))}
      </div>
      {filters.map((filter, i) => {
        const name = filterNames[filter.kind.type];
        const update = (patch: Partial<LayerFilter>) =>
          save(filters.map((f, index) => index === i ? { ...f, ...patch } : f));
        return (
          <div key={filter.id} role="group" aria-label={`${i + 1}. ${name}`}
            className="space-y-2 rounded-md border border-line bg-raised p-2">
            <div className="flex items-center gap-1">
              <label className="mr-auto flex min-h-7 items-center gap-2 font-medium">
                <input type="checkbox" checked={filter.enabled} aria-label={`${name}を有効にする`}
                  onChange={(e) => update({ enabled: e.target.checked })} />
                {name}
              </label>
              <button type="button" className="btn btn-icon" aria-label={`${name}を上へ`}
                disabled={i === 0} onClick={() => move(i, i - 1)}><ArrowUp size={14} /></button>
              <button type="button" className="btn btn-icon" aria-label={`${name}を下へ`}
                disabled={i === filters.length - 1} onClick={() => move(i, i + 1)}><ArrowDown size={14} /></button>
              <button type="button" className="btn btn-icon" aria-label={`${name}を削除`}
                onClick={() => save(filters.filter((_, index) => index !== i))}><Trash2 size={14} /></button>
            </div>
            <FilterControls kind={filter.kind} change={(kind) => update({ kind })} />
          </div>
        );
      })}
    </section>
  );
}

function LayerForm({ layer }: { layer: Layer }) {
  const nameGroup = useRef(Symbol());
  const editGroup = useRef<symbol | undefined>(undefined);
  const patch = (value: Partial<Transform>) =>
    useStudio.getState().patchLayer(layer.id, (l) => ({
      ...l,
      transform: { ...l.transform, ...value },
    }), undefined, editGroup.current);
  const width = useStudio((s) => s.project.canvas_width);
  const height = useStudio((s) => s.project.canvas_height);
  const t = layer.transform;
  const scale = t.width && t.height ? Math.min(width / t.width, height / t.height) : 1;
  const presets: [string, Partial<Transform>][] = [
    ["画面にフィット", {
      x: (width - t.width * scale) / 2, y: (height - t.height * scale) / 2,
      width: t.width * scale, height: t.height * scale,
    }],
    ["引き伸ばし", { x: 0, y: 0, width, height }],
    ["水平中央", { x: (width - t.width) / 2 }],
    ["垂直中央", { y: (height - t.height) / 2 }],
    ["回転リセット", { rotation: 0 }],
  ];
  const privacy = isPrivacyLayer(layer);

  return (
    <div
      onPointerDownCapture={(event) => {
        editGroup.current = event.target instanceof HTMLInputElement && event.target.type === "range" ? Symbol() : undefined;
      }}
      onPointerUpCapture={() => { editGroup.current = undefined; }}
      onPointerCancelCapture={() => { editGroup.current = undefined; }}
    >
      <div className="section space-y-2">
        <label className="block">
          <span className="label">{KIND_LABEL[layer.kind.kind]} の名前</span>
          <input
            className="field"
            value={layer.name}
            onFocus={() => { nameGroup.current = Symbol(); }}
            onChange={(event) =>
              useStudio
                .getState()
                .patchLayer(layer.id, (l) => ({ ...l, name: event.target.value }), undefined, nameGroup.current)
            }
          />
        </label>
        {privacy && (
          <p className="flex gap-2 rounded-md border border-warn/35 p-2 text-[11px] text-warn">
            <ShieldCheck size={14} className="mt-0.5 flex-none" />
            不透明のまま全スライドの最前面を覆います。位置とサイズは全スライド共通です。
          </p>
        )}
      </div>
      {!privacy && (
        <div className="section">
          <h3 className="heading mb-2">内容</h3>
          <KindEditor layer={layer} />
        </div>
      )}
      <div className="section">
        <h3 className="heading mb-2">位置とサイズ</h3>
        <div className="mb-2 flex flex-wrap gap-1">
          {presets.map(([label, value]) => (
            <button type="button" key={label} className="btn !px-2" disabled={t.locked}
              onClick={() => patch(value)}>{label}</button>
          ))}
        </div>
        <div className="grid grid-cols-2 gap-2">
          <NumberField label="X" value={t.x} disabled={t.locked} onCommit={(x) => patch({ x })} />
          <NumberField label="Y" value={t.y} disabled={t.locked} onCommit={(y) => patch({ y })} />
          <NumberField label="幅" value={t.width} min={1} disabled={t.locked} onCommit={(width) => patch({ width })} />
          <NumberField label="高さ" value={t.height} min={1} disabled={t.locked} onCommit={(height) => patch({ height })} />
        </div>
      </div>
      {!privacy && (
        <>
          <div className="section space-y-2">
            <h3 className="heading">見た目</h3>
            <Slider
              label="不透明度"
              value={Math.round(t.opacity * 100)}
              min={0}
              max={100}
              display={`${Math.round(t.opacity * 100)}%`}
              onChange={(value) => patch({ opacity: value / 100 })}
            />
            <Slider
              label="角丸"
              value={t.corner_radius}
              min={0}
              max={200}
              display={`${Math.round(t.corner_radius)} px`}
              onChange={(corner_radius) => patch({ corner_radius })}
            />
            <Slider
              label="ぼかし（このソースの中身）"
              value={t.blur_radius}
              min={0}
              max={128}
              display={`${Math.round(t.blur_radius)} px`}
              onChange={(blur_radius) => patch({ blur_radius })}
            />
          </div>
          <div className="section">
            <h3 className="heading mb-2">クロップ</h3>
            <div className="grid grid-cols-2 gap-x-3 gap-y-2">
              {(
                [
                  ["left", "左"],
                  ["right", "右"],
                  ["top", "上"],
                  ["bottom", "下"],
                ] as const
              ).map(([side, label]) => (
                <Slider
                  key={side}
                  label={label}
                  value={Math.round(t.crop[side] * 100)}
                  min={0}
                  max={90}
                  display={`${Math.round(t.crop[side] * 100)}%`}
                  onChange={(value) => patch({ crop: { ...t.crop, [side]: value / 100 } })}
                />
              ))}
            </div>
          </div>
          {t.blur_radius > 0 ? (
            <p className="section text-muted">目隠しを保護するため、ぼかしがある間はフィルタを適用しません。</p>
          ) : <FilterEditor layer={layer} />}
        </>
      )}
    </div>
  );
}

export function Inspector() {
  const layer = useStudio((s) =>
    currentSlide(s)?.layers.find((l) => l.id === s.selectedLayerId),
  );
  const canvas = useStudio((s) => s.project.dual_canvas);
  const fps = useStudio((s) => s.project.output.fps);
  const view = useStudio((s) => s.studioMode.enabled && s.viewMode === "dual" ? "landscape" : s.viewMode);
  if (layer) return <LayerForm key={layer.id} layer={layer} />;
  return (
    <div>
      <section aria-labelledby="inspector-layer" className="p-3">
        <h3 id="inspector-layer" className="heading mb-2">
          ソース
        </h3>
        <div className="flex flex-col items-center gap-2 rounded-md border border-dashed border-line-strong px-3 py-5 text-center text-muted">
          <MousePointerClick size={18} aria-hidden />
          <p className="leading-6 text-balance">
            キャンバスか一覧でソースを選ぶと、<br />
            位置や見た目を編集できます。
          </p>
        </div>
      </section>
      <section aria-labelledby="inspector-canvas" className="border-t-8 border-obsidian">
        <h3
          id="inspector-canvas"
          className="flex items-center gap-2 border-b border-line bg-raised px-3 py-2 text-[12px] font-semibold text-ink"
        >
          <Frame size={14} aria-hidden />
          キャンバス全体の設定
        </h3>
        <dl className="section space-y-2 text-muted">
          {(["landscape", "portrait"] as const).map((orientation) =>
            (view === "dual" || view === orientation) && (
              <div key={orientation} className="flex justify-between">
                <dt>{orientation === "landscape" ? "横" : "縦"}の解像度</dt>
                <dd className="num text-ink">{canvas[orientation].width} × {canvas[orientation].height} px</dd>
              </div>
            )
          )}
          <div className="flex justify-between">
            <dt>出力フレームレート</dt>
            <dd className="num text-ink">{fps} fps</dd>
          </div>
        </dl>
        <div className="section">
          <h4 className="heading mb-2">縦 9:16 の作り方</h4>
          <label className="flex items-start gap-2">
            <input
              type="checkbox"
              className="mt-[3px] flex-none"
              checked={canvas.auto_reframe}
              onChange={(event) => useStudio.getState().setAutoReframe(event.target.checked)}
            />
            <span>自動リフレーム（中央を切り抜いて全面表示）</span>
          </label>
        </div>
      </section>
    </div>
  );
}
