import type { GameCaptureDetailsV2 } from "./types";

const exact = (value: unknown, keys: string[]): value is Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value)
  && Object.keys(value).length === keys.length && keys.every(key => Object.hasOwn(value, key));

const apis = ["dx11", "dx12", "vulkan"];
const states = ["idle", "starting", "hook_active", "wgc_starting", "wgc_fallback", "unavailable"];
const reasons = ["unsupported_platform", "wgc_unavailable", "anti_cheat_guard", "unsigned_hook",
  "hook_timeout", "hook_unavailable", "process_exited"];

export function isGameCaptureDetailsV2(value: unknown): value is GameCaptureDetailsV2 {
  if (!exact(value, ["schemaVersion", "supportedGraphicsApis", "vulkanLayer", "status", "frame"])) return false;
  const { schemaVersion, supportedGraphicsApis: list, vulkanLayer, status, frame } = value;
  if (schemaVersion !== 2 || !Array.isArray(list)
    || (list.length !== 0 && (list.length !== apis.length || !apis.every((api, i) => list[i] === api)))
    || typeof vulkanLayer !== "string" || !["ready", "missing", "invalid", "disabled", "unsupported"].includes(vulkanLayer)
    || !exact(status, ["generation", "mode", "state", "reason"])) return false;
  const { generation, mode, state, reason } = status;
  if (typeof generation !== "number" || !Number.isInteger(generation) || generation < 0 || generation > 0xffffffff
    || mode !== "auto" || typeof state !== "string" || !states.includes(state)
    || (reason !== null && (typeof reason !== "string" || !reasons.includes(reason)))) return false;
  if (frame === null) return true;
  if (state !== "hook_active" || !list.length || !exact(frame, ["graphicsApi", "colorSpace", "toneMap", "sdrWhiteNits"])) return false;
  const { graphicsApi, colorSpace, toneMap, sdrWhiteNits } = frame;
  if (typeof graphicsApi !== "string" || !apis.includes(graphicsApi)) return false;
  return colorSpace === "sdr_srgb" ? toneMap === "none" && sdrWhiteNits === null
    : (colorSpace === "hdr10_pq" || colorSpace === "hdr_scrgb_linear") && toneMap === "hdr_to_sdr"
      && typeof sdrWhiteNits === "number" && sdrWhiteNits >= 80 && sdrWhiteNits <= 1000;
}
