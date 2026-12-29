import { SUBTITLE_STYLES, type SubtitleStyle } from "../lib/types";
import { useStudio } from "../store/studio";

const labels: Record<SubtitleStyle, string> = {
  classic: "クラシック", outline: "アウトライン", youtube: "YouTube", cinema: "シネマ",
};

export function SubtitleStyleSelect() {
  const style = useStudio((s) => s.project.subtitle_style ?? "classic");
  const setStyle = useStudio((s) => s.setSubtitleStyle);
  return (
    <label className="block">
      <span className="label">字幕スタイル</span>
      <select className="field" aria-label="字幕スタイル" value={style}
        onChange={(e) => void setStyle(e.target.value as SubtitleStyle)}>
        {SUBTITLE_STYLES.map((value) => <option key={value} value={value}>{labels[value]}</option>)}
      </select>
    </label>
  );
}
