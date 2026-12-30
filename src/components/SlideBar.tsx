import { Copy, Pencil, Play, Plus, Trash2 } from "lucide-react";
import { useRef, useState } from "react";
import { stingerConfig } from "../lib/scene";
import type { MagicMoveTransition, StingerConfig, TransitionKind } from "../lib/types";
import { currentSlide, useStudio } from "../store/studio";
import { SlideThumbnail } from "./SlideThumbnail";
import { Segmented } from "./ui";

const transitionNames: Record<TransitionKind, string> = {
  stinger: "スティンガー",
  magic_move: "Magic Move", cut: "カット", fade: "フェード", fade_to_color: "カラーへフェード",
  swipe_left: "スワイプ（左から）", swipe_right: "スワイプ（右から）",
  swipe_up: "スワイプ（上から）", swipe_down: "スワイプ（下から）",
  slide_left: "スライド（左から）", slide_right: "スライド（右から）",
  slide_up: "スライド（上から）", slide_down: "スライド（下から）",
  zoom_in: "ズームイン",
  zoom_out: "ズームアウト",
  cross_zoom: "クロスズーム",
  iris_open: "アイリス（開く）",
  iris_close: "アイリス（閉じる）",
  diamond_wipe: "ひし形ワイプ",
  clock_wipe: "時計回りワイプ",
  barn_door_open: "両開きワイプ",
  barn_door_close: "両閉じワイプ",
  diagonal_wipe: "斜めワイプ",
  blinds_horizontal: "横ブラインド",
  blinds_vertical: "縦ブラインド",
  pixelate: "モザイク",
  flash: "フラッシュ",
  glitch: "グリッチ",
};

const transitionGroups = [
  { label: "基本", kinds: ["magic_move", "cut", "fade", "fade_to_color", "stinger"] },
  { label: "スワイプ・スライド", kinds: ["swipe_left", "swipe_right", "swipe_up", "swipe_down", "slide_left", "slide_right", "slide_up", "slide_down"] },
  { label: "ズーム", kinds: ["zoom_in", "zoom_out", "cross_zoom"] },
  { label: "シェイプ・ワイプ", kinds: ["iris_open", "iris_close", "diamond_wipe", "clock_wipe", "barn_door_open", "barn_door_close", "diagonal_wipe", "blinds_horizontal", "blinds_vertical"] },
  { label: "エフェクト", kinds: ["pixelate", "flash", "glitch"] },
] as const;

function StingerField({ label, value, max, step, disabled, save }: {
  label: string;
  value: string | number;
  max?: number;
  step?: number;
  disabled?: boolean;
  save(value: string): void;
}) {
  const numeric = typeof value === "number";
  const [draft, setDraft] = useState<{ original: typeof value; text: string }>();
  const text = draft?.original === value ? draft.text : undefined;
  const commit = () => {
    if (!numeric && text !== undefined) save(text);
    setDraft(undefined);
  };
  return (
    <label className="flex min-w-0 items-center gap-2 text-xs">
      <span className="shrink-0">{label}</span>
      <input className={`field min-w-0 focus-visible:ring-2 focus-visible:ring-select ${numeric ? "!w-20" : "!w-48"}`}
        type={numeric ? "number" : "text"} disabled={disabled}
        min={numeric ? 0 : undefined} max={max} step={step}
        value={text ?? value}
        onChange={({ currentTarget }) => {
          if (numeric && Number.isFinite(currentTarget.valueAsNumber)) {
            save(currentTarget.value);
            setDraft(undefined);
          } else {
            setDraft({ original: value, text: currentTarget.value });
          }
        }}
        onBlur={commit}
        onKeyDown={(e) => {
          if (e.nativeEvent.isComposing) return;
          if (e.key === "Escape") setDraft(undefined);
          if (e.key === "Enter") {
            e.preventDefault();
            commit();
          }
        }} />
    </label>
  );
}

function StingerControls({ timing }: { timing: MagicMoveTransition }) {
  const config = stingerConfig(timing);
  const patch = (changes: Partial<StingerConfig>) =>
    useStudio.getState().updateTransition({ stinger: { ...config, ...changes } });
  return (
    <>
      <StingerField label="スティンガーパス" value={config.path} save={(path) => patch({ path })} />
      <StingerField label="カット位置 (ms)" value={config.cut_point_ms} max={timing.duration_ms} step={1}
        save={(v) => patch({ cut_point_ms: Number(v) })} />
      <label className="flex items-center gap-2 text-xs">
        <input type="checkbox" className="focus-visible:ring-2 focus-visible:ring-select"
          checked={config.audio_enabled} onChange={(e) => patch({ audio_enabled: e.target.checked })} />
        スティンガー音声
      </label>
      <StingerField label="音量" value={Number(config.audio_volume.toPrecision(7))} max={2} step={0.01}
        disabled={!config.audio_enabled} save={(v) => patch({ audio_volume: Number(v) })} />
    </>
  );
}

export function SlideBar() {
  const slides = useStudio((s) => s.project.slides);
  const current = useStudio((s) => currentSlide(s));
  const { selectSlide, addSlide, deleteSlide, updateTransition, replayTransition } =
    useStudio.getState();
  const durationGroup = useRef<symbol | undefined>(undefined);
  const [editing, setEditing] = useState<string | null>(null);
  const [confirming, setConfirming] = useState<string | null>(null);

  return (
    <section aria-label="Magic Move スライド" className="min-w-0 flex-1 bg-panel">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1.5 border-b border-line px-3 py-1.5">
        {current && (
          <div role="group" aria-label={`選択中のスライド: ${current.name}`}
            className="flex items-center gap-1 rounded-md border border-line-strong pl-2">
            {editing !== current.id && (
              <span className="max-w-28 truncate text-xs font-medium" title={current.name}>{current.name}</span>
            )}
            {editing === current.id ? (
              <input autoFocus className="field !w-32" aria-label="スライド名" defaultValue={current.name}
                onFocus={(e) => e.target.select()}
                onKeyDown={(e) => {
                  if (e.nativeEvent.isComposing) return;
                  if (e.key === "Escape") e.currentTarget.value = current.name;
                  if (e.key === "Enter" || e.key === "Escape") e.currentTarget.blur();
                }}
                onBlur={(e) => {
                  setEditing(null);
                  void useStudio.getState().renameSlide(current.id, e.target.value);
                }} />
            ) : (
              <button className="btn btn-icon btn-quiet" aria-label="スライド名を変更" title={`「${current.name}」の名前を変更`}
                onClick={() => setEditing(current.id)}><Pencil size={14} /></button>
            )}
            <button className="btn btn-icon btn-quiet" aria-label="スライドを複製" title={`「${current.name}」を複製`}
              onClick={() => void useStudio.getState().duplicateSlide()}><Copy size={14} /></button>
          </div>
        )}
        <h2 className="heading">切り替え</h2>
        {current && (
          <>
            <select className="field !w-auto min-w-0 max-w-full" aria-label="トランジション種別"
              value={current.transition.kind ?? "magic_move"}
              onChange={(e) => {
                const kind = e.target.value as TransitionKind;
                updateTransition(kind === "stinger" ? { kind, stinger: stingerConfig(current.transition) } : { kind });
              }}>
              {transitionGroups.map(({ label, kinds }) => (
                <optgroup key={label} label={label}>
                  {kinds.map((kind) => <option key={kind} value={kind}>{transitionNames[kind]}</option>)}
                </optgroup>
              ))}
            </select>
            {current.transition.kind === "stinger" && (
              <StingerControls key={current.id} timing={current.transition} />
            )}
            {current.transition.kind === "fade_to_color" && (
              <input type="color" aria-label="フェード色" className="field !w-12"
                value={"#" + (current.transition.fade_color ?? [0, 0, 0]).map((c) => c.toString(16).padStart(2, "0")).join("")}
                onChange={(e) => {
                  const rgb = parseInt(e.target.value.slice(1), 16);
                  updateTransition({ fade_color: [rgb >> 16, (rgb >> 8) & 255, rgb & 255] });
                }} />
            )}
            {current.transition.kind !== "cut" && <>
              <Segmented
                label="イージング"
                disabled={current.transition.kind === "stinger"}
                value={current.transition.easing}
                options={[
                  { value: "linear", label: "Linear" },
                  { value: "ease_in_out", label: "EaseInOut" },
                  { value: "spring", label: "Spring" },
                ]}
                onChange={(easing) => updateTransition({ easing })}
              />
              <label className="flex items-center gap-2">
                <span className="sr-only">遷移時間</span>
                <input
                  type="range"
                  className="!w-28"
                  min={0}
                  max={2000}
                  step={50}
                  value={current.transition.duration_ms}
                  aria-valuetext={`${current.transition.duration_ms} ミリ秒`}
                  onPointerDown={() => { durationGroup.current = Symbol(); }}
                  onPointerUp={() => { durationGroup.current = undefined; }}
                  onPointerCancel={() => { durationGroup.current = undefined; }}
                  onBlur={() => { durationGroup.current = undefined; }}
                  onChange={(event) =>
                    updateTransition({ duration_ms: Number(event.target.value) }, durationGroup.current)
                  }
                />
                <span className="num w-14 text-[11px] text-muted">
                  {current.transition.duration_ms} ms
                </span>
              </label>
            </>}
            <button
              type="button"
              className="btn btn-quiet"
              disabled={slides.length < 2}
              onClick={() => void replayTransition()}
            >
              <Play size={13} aria-hidden />
              遷移を再生
            </button>
          </>
        )}
      </div>
      <ol className="flex gap-2 overflow-x-auto p-2.5">
        {slides.map((slide, index) => {
          const active = slide.id === current?.id;
          return (
            <li key={slide.id} className="group relative flex-none">
              <button
                type="button"
                aria-pressed={active}
                aria-label={`スライド ${index + 1}: ${slide.name}`}
                onClick={() => void selectSlide(slide.id)}
                onDoubleClick={() => setEditing(slide.id)}
                onKeyDown={(e) => { if (active && e.key === "F2") setEditing(slide.id); }}
                className="selectable block overflow-hidden rounded-md border"
              >
                <SlideThumbnail slide={slide} className="block h-[63px] w-28 bg-obsidian object-contain" />
                <span className="flex w-28 gap-1.5 px-1.5 text-[11px]">
                  <span className={active ? "num text-select" : "num text-faint"}>{index + 1}</span>
                  <span className="truncate">{slide.name}</span>
                </span>
              </button>
              {slides.length > 1 &&
                (confirming === slide.id ? (
                  <div className="absolute inset-x-0 top-0 flex h-[63px] flex-col items-center justify-center gap-1 rounded-t-md bg-obsidian/90">
                    <button
                      type="button"
                      className="btn !min-h-6 !border-rec !text-[11px] text-rec"
                      autoFocus
                      onClick={() => {
                        setConfirming(null);
                        void deleteSlide(slide.id);
                      }}
                    >
                      削除する
                    </button>
                    <button
                      type="button"
                      className="btn btn-quiet !min-h-5 !text-[11px]"
                      onClick={() => setConfirming(null)}
                    >
                      やめる
                    </button>
                  </div>
                ) : (
                  <button
                    type="button"
                    className="btn btn-icon absolute top-1 right-1 !min-h-6 !w-6 opacity-0 group-hover:opacity-100 focus-visible:opacity-100"
                    aria-label={`${slide.name} を削除`}
                    onClick={() => setConfirming(slide.id)}
                  >
                    <Trash2 size={12} />
                  </button>
                ))}
            </li>
          );
        })}
        <li className="flex-none">
          <button type="button" className="btn h-full w-20 flex-col !gap-0.5" onClick={() => void addSlide()}>
            <Plus size={16} />
            <span className="text-[11px]">追加</span>
          </button>
        </li>
      </ol>
    </section>
  );
}
