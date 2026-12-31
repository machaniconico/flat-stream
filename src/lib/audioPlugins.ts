import type { AudioPluginParamDescriptor, AudioPluginSlot, AudioSourceConfig } from "./types";

function validId(value: unknown, max: number): value is string {
  return typeof value === "string" && value.length <= max && /^[a-zA-Z0-9][a-zA-Z0-9._-]*$/.test(value);
}

export function validState(value: unknown): value is string {
  if (typeof value !== "string" || !value.length || value.length > 262144 || value.length % 4) return false;
  // The last sextet must leave all unused bits zero.
  return /^[a-zA-Z0-9+/]+={0,2}$/.test(value) &&
    (!value.endsWith("=") || /(?:[AEIMQUYcgkosw048]=|[AQgw]==)$/.test(value));
}

export function normalizePluginChain(raw: unknown): AudioPluginSlot[] {
  const slots: AudioPluginSlot[] = [];
  if (!Array.isArray(raw)) return slots;
  for (const entry of raw) {
    if (!entry || typeof entry !== "object") continue;
    const { id, plugin_id, format, enabled, bypass_on_error, state_b64 } = entry;
    if (!validId(id, 64) || !validId(plugin_id, 128) || slots.some((s) => s.id === id)) continue;
    if (format !== "vst3" && format !== "clap" && format !== "vst2") continue;
    const label = typeof entry.name === "string" ? entry.name.replace(/^ +| +$/g, "") : "";
    const name = !label || /[\p{Cc}\p{Cs}]/u.test(label) || new TextEncoder().encode(label).length > 128
      ? plugin_id : label;
    slots.push({
      id, plugin_id, name, format,
      enabled: enabled !== false,
      bypass_on_error: bypass_on_error !== false,
      ...(validState(state_b64) ? { state_b64 } : {}),
    });
    if (slots.length === 8) break;
  }
  return slots;
}

// Match native generation identity without copying large state strings
// on every fader move. A display-name edit keeps the current snapshot.
export function samePluginChains(sources: AudioSourceConfig[], previous: AudioSourceConfig[]) {
  const configured = sources.filter((s) => s.plugin_chain?.length);
  const prior = previous.filter((s) => s.plugin_chain?.length);
  return configured.length === prior.length && configured.every((source, i) => {
    const old = prior[i]!;
    return old.id === source.id && old.plugin_chain?.length === source.plugin_chain?.length &&
      source.plugin_chain?.every((slot, j) => {
        const other = old.plugin_chain![j]!;
        return slot.id === other.id && slot.plugin_id === other.plugin_id && slot.format === other.format &&
          slot.enabled === other.enabled && (slot.state_b64 === other.state_b64 || pluginInstance(slot) === pluginInstance(other));
      });
  });
}

export function validParam(p: AudioPluginParamDescriptor): boolean {
  const text = (value: string, max: number) => typeof value === "string" &&
    !/[\p{Cc}\p{Cs}]/u.test(value) && new TextEncoder().encode(value).length <= max;
  return !!p && Object.keys(p).length === 7 && validId(p.id, 64) && !!p.name && text(p.name, 128) &&
    text(p.unit, 32) && Number.isFinite(p.min) && Number.isFinite(p.max) && p.min < p.max &&
    Number.isFinite(p.max - p.min) && [p.default_value, p.value].every((v) =>
      Number.isFinite(v) && p.min <= v && v <= p.max);
}

// Sanitization creates fresh slot objects. Carry identity only through edits
// that retained the existing bytes or an explicit in-place acknowledgement.
let sequence = 0;
const instances = new WeakMap<AudioPluginSlot, number>();
export function pluginInstance(slot: AudioPluginSlot) {
  let identity = instances.get(slot);
  if (identity === undefined) instances.set(slot, identity = ++sequence);
  return identity;
}

export function retainPluginInstance(previous: AudioPluginSlot, next: AudioPluginSlot) {
  instances.set(next, pluginInstance(previous));
  return next;
}
