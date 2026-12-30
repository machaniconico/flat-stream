import { useEffect, useRef } from "react";
import { composeProgram } from "../lib/compositor";
import type { Slide } from "../lib/types";
import { useStudio } from "../store/studio";

export function SlideThumbnail({ slide, className }: { slide: Slide; className?: string }) {
  const ref = useRef<HTMLCanvasElement>(null);
  const project = useStudio((s) => s.project);
  const { width, height } = project.dual_canvas.landscape;
  const scale = Math.min(1, 320 / width, 180 / height);
  const thumbnailWidth = Math.max(1, Math.round(width * scale));
  const thumbnailHeight = Math.max(1, Math.round(height * scale));
  useEffect(() => {
    const ctx = ref.current?.getContext("2d");
    if (!ctx) return;
    ctx.setTransform(thumbnailWidth / width, 0, 0, thumbnailHeight / height, 0, 0);
    composeProgram(ctx, {
      preview: true,
      project,
      slide,
      subtitle: { state: "slide" },
      subtitleEnabled: true,
      vertical: false,
      time: 0,
    });
  }, [project, slide, width, height, thumbnailWidth, thumbnailHeight]);
  return <canvas ref={ref} width={thumbnailWidth} height={thumbnailHeight} aria-hidden className={className} />;
}
