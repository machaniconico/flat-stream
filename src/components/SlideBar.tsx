import { Play, Plus, Trash2 } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { composeProgram } from "../lib/compositor";
import type { Slide } from "../lib/types";
import { currentSlide, useStudio } from "../store/studio";
import { Segmented } from "./ui";

function Thumbnail({ slide }: { slide: Slide }) {
  const ref = useRef<HTMLCanvasElement>(null);
  const project = useStudio((s) => s.project);
  useEffect(() => {
    const ctx = ref.current?.getContext("2d");
    if (!ctx) return;
    const { width, height } = project.dual_canvas.landscape;
    ctx.setTransform(224 / width, 0, 0, 126 / height, 0, 0);
    composeProgram(ctx, {
      project,
      slide,
      subtitle: { state: "slide" },
      subtitleEnabled: true,
      vertical: false,
      time: 0,
    });
  }, [project, slide]);
  return <canvas ref={ref} width={224} height={126} aria-hidden className="block h-[63px] w-28" />;
}

export function SlideBar() {
  const slides = useStudio((s) => s.project.slides);
  const current = useStudio((s) => currentSlide(s));
  const { selectSlide, addSlide, deleteSlide, updateTransition, replayTransition } =
    useStudio.getState();
  const [confirming, setConfirming] = useState<string | null>(null);

  return (
    <section aria-label="Magic Move スライド" className="border-t border-line bg-panel">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1.5 border-b border-line px-3 py-1.5">
        <h2 className="heading">Magic Move</h2>
        {current && (
          <>
            <Segmented
              label="イージング"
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
                onChange={(event) =>
                  updateTransition({ duration_ms: Number(event.target.value) })
                }
              />
              <span className="num w-14 text-[11px] text-muted">
                {current.transition.duration_ms} ms
              </span>
            </label>
            <button
              type="button"
              className="btn btn-quiet"
              disabled={slides.length < 2}
              onClick={() => void replayTransition()}
            >
              <Play size={13} />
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
                className={`block overflow-hidden rounded-md border ${
                  active ? "border-select ring-1 ring-select" : "border-line hover:border-line-strong"
                }`}
              >
                <Thumbnail slide={slide} />
                <span className="flex w-28 gap-1.5 bg-raised px-1.5 text-[11px]">
                  <span className="num text-faint">{index + 1}</span>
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
