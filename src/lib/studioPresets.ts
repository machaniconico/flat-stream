import type { OptimizeGoal, PresetKind } from "./types";

export const PRESETS: { value: PresetKind; label: string; name: string; goal: OptimizeGoal }[] = [
  { value: "game_stream", label: "ゲーム配信", name: "Game Stream", goal: "game" },
  { value: "talk_camera", label: "雑談・カメラ", name: "Talk Camera", goal: "talk" },
  { value: "tech_presentation", label: "技術解説", name: "Tech Presentation", goal: "presentation" },
];
