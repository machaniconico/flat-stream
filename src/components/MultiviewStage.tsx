import { useId, useRef, type Ref } from "react";
import { QUICK_FADE } from "../lib/scene";
import type { Slide } from "../lib/types";
import { currentSlide, useStudio } from "../store/studio";
import { MonitorFeed } from "./CanvasStage";
import { SlideThumbnail } from "./SlideThumbnail";
import { Segmented } from "./ui";

export type MultiviewDensity = "auto" | "2" | "3" | "4";

const DENSITIES: { value: MultiviewDensity; label: string }[] = [
  { value: "auto", label: "自動" },
  { value: "2", label: "2列" },
  { value: "3", label: "3列" },
  { value: "4", label: "4列" },
];

function Monitor({ role, slide, standby = false, onAir = false }: {
  role: "PREVIEW" | "PROGRAM";
  slide?: Slide | null;
  standby?: boolean;
  onAir?: boolean;
}) {
  return (
    <figure className="multiview-monitor" data-tally={standby ? "neutral" : role.toLowerCase()}>
      <figcaption>
        <span className="multiview-role">{role}</span>
        <span className="multiview-name" title={slide?.name}>
          {standby ? "待機" : slide?.name ?? "スライドなし"}
        </span>
        {onAir && <span className="multiview-role multiview-air">ON AIR</span>}
      </figcaption>
      <div className="multiview-feed">
        {!standby && <MonitorFeed program={role === "PROGRAM"} label={`${role} ${slide?.name ?? "スライドなし"}`} />}
      </div>
    </figure>
  );
}

export function MultiviewStage({ ref, density, onDensityChange }: {
  ref: Ref<HTMLElement>;
  density: MultiviewDensity;
  onDensityChange: (density: MultiviewDensity) => void;
}) {
  const slides = useStudio((s) => s.project.slides);
  const studio = useStudio((s) => s.studioMode.enabled);
  const selected = useStudio(currentSlide);
  const program = useStudio((s) => s.studioMode.enabled ? s.studioMode.programSlide : currentSlide(s));
  const programId = useStudio((s) => s.studioMode.enabled ? s.studioMode.programSlideId : currentSlide(s)?.id);
  const onAir = useStudio((s) => Boolean(s.output?.streaming.live || s.output?.recording.live));
  const busy = useStudio((s) => s.pending.studio || s.pending.slideTake || s.pending.project);
  const swap = useStudio((s) => s.swapAfterTransition);
  const { selectSlide, takeSlideToProgram, transitionToProgram } = useStudio.getState();
  const click = useRef<{ id: string; acknowledgement: ReturnType<typeof selectSlide> } | null>(null);
  const canTake = studio && !busy;
  const tallyId = useId();

  return (
    <main id="multiview-stage" ref={ref} tabIndex={-1} aria-label="マルチビュー" className="multiview">
      <div className="multiview-monitors" aria-label="モニター" role="group">
        <Monitor role="PREVIEW" slide={studio ? selected : null} standby={!studio} />
        <Monitor role="PROGRAM" slide={program} onAir={onAir} />
      </div>
      <div className="multiview-toolbar">
        <Segmented label="表示列数" value={density} options={DENSITIES} onChange={onDensityChange} />
        {studio && (
          <div className="multiview-quick" role="group" aria-label="即時送出">
            <button className="btn" type="button" disabled={!canTake || !selected}
              onClick={() => selected && void transitionToProgram({ duration_ms: 0, swap }, selected.id)}>クイックテイク</button>
            <button className="btn" type="button" disabled={!canTake || !selected}
              onClick={() => selected && void transitionToProgram({ ...QUICK_FADE, swap }, selected.id)}>クイックフェード</button>
          </div>
        )}
      </div>
      <div className="multiview-scroll">
        {slides.length === 0 ? <p className="multiview-empty">スライドがありません</p> : (
          <ol className="multiview-grid" aria-label="スライド一覧" role="list" data-density={density}>
            {slides.map((slide, index) => {
              const isProgram = slide.id === programId;
              const isPreview = studio && slide.id === selected?.id;
              const label = `スライド ${index + 1}: ${slide.name}`;
              const tally = isProgram || isPreview ? `${tallyId}-${index}` : undefined;
              return (
                <li key={slide.id} className="multiview-tile" data-tally={isProgram ? "program" : isPreview ? "preview" : "neutral"}>
                  <button
                    type="button"
                    className="multiview-select"
                    aria-pressed={slide.id === selected?.id}
                    aria-label={label}
                    aria-describedby={tally}
                    title={slide.name}
                    onClick={(event) => {
                      if (event.detail > 1) return;
                      click.current = { id: slide.id, acknowledgement: selectSlide(slide.id) };
                    }}
                    onDoubleClick={() => {
                      const selection = click.current;
                      click.current = null;
                      if (canTake) void takeSlideToProgram(slide.id, selection?.id === slide.id ? selection.acknowledgement : undefined);
                    }}
                  >
                    <SlideThumbnail slide={slide} className="multiview-thumbnail" />
                    <span className="multiview-caption">
                      <span className="num multiview-index">{index + 1}</span>
                      <span className="multiview-name">{slide.name}</span>
                    </span>
                  </button>
                  {(studio || isProgram) && (
                    <div className="multiview-tile-actions">
                      {tally && (
                        <span id={tally} className="multiview-tile-tally">
                          {isPreview && <span className="multiview-role" data-role="preview">PREVIEW</span>}
                          {isProgram && <span className="multiview-role" data-role="program">PROGRAM</span>}
                        </span>
                      )}
                      {studio && (
                        <button type="button" className="btn multiview-send" disabled={!canTake}
                          aria-label={`${label} を送出`} onClick={() => void takeSlideToProgram(slide.id)}>送出</button>
                      )}
                    </div>
                  )}
                </li>
              );
            })}
          </ol>
        )}
      </div>
    </main>
  );
}
