// Keep offsets into the original line, even across nested percent and JSON escapes.
const marker = "[REDACTED]";
const root = /(?:file:\/\/(?:localhost(?=\/))?\/?(?=[a-z]:)|file:\/\/(?:localhost)?)?(\/(?:Users|home)\/+|[a-z]:[\\/]+users[\\/]+)/gi;
const terminal = /[",\]})]/;
const absolute = /^[\s\u0085]+(?:\/|[a-z]:[\\/]|file:\/\/)/i;

function percentCharacter(view: string, start: number) {
  for (let n = 3; n <= 12 && view[start + n - 3] === "%"; n += 3) {
    try {
      return { value: decodeURIComponent(view.slice(start, start + n)), width: n };
    } catch {
      // A multi-byte character needs another encoded byte.
    }
  }
}

// A surrogate is valid only as half of a high + low pair, as in Rust's `char`.
function unicodeEscape(view: string, start: number) {
  const unit = (at: number) => {
    const text = view.slice(at, at + 6);
    return /^\\u[\da-fA-F]{4}$/.test(text) ? parseInt(text.slice(2), 16) : undefined;
  };
  const high = unit(start);
  if (high === undefined) return;
  if (high < 0xD800 || high > 0xDFFF) return { value: String.fromCharCode(high), width: 6 };
  const low = unit(start + 6);
  if (high > 0xDBFF || low === undefined || low < 0xDC00 || low > 0xDFFF) return { value: undefined, width: 6 };
  return { value: String.fromCharCode(high, low), width: 12 };
}

function decodeLayer(view: string, offsets: number[]) {
  const next: number[] = [];
  let text = "";
  for (let i = 0; i < view.length;) {
    let value = view[i]!;
    let width = 1;
    if (value === "\\") {
      if (view[i + 1] === "/" || view[i + 1] === "\\") {
        value = view[i + 1]!;
        width = 2;
      } else {
        const decoded = unicodeEscape(view, i);
        if (decoded?.value) ({ value, width } = decoded);
      }
    } else if (value === "%") {
      const decoded = percentCharacter(view, i);
      if (decoded) ({ value, width } = decoded);
    }
    for (let j = 0; j < value.length; j++) next.push(offsets[i]!);
    text += value;
    i += width;
  }
  next.push(offsets[view.length]!);
  return { text, next };
}

function redactLine(raw: string) {
  if (!/[\\/%]/.test(raw)) return raw;
  let view = raw;
  let offsets = Array.from({ length: raw.length + 1 }, (_, i) => i);
  const spans = new Map<number, [number, number]>();
  for (let depth = 0; depth <= 8; depth++) {
    // Rust tries every index, so "/Users/" inside "C:/Users/" is a root of its own.
    root.lastIndex = 0;
    for (let match = root.exec(view); match; match = root.exec(view)) {
      root.lastIndex = match.index + 1;
      const before = view[match.index - 1];
      if (before && !/[\s\u0085"'([{=,:;<]/.test(before)) continue;
      const path = match[1]!;
      const windows = path[0] !== "/";
      if (!windows && !path.startsWith("/Users/") && !path.startsWith("/home/")) continue;
      const start = match.index + match[0].length;
      let end = start;
      if (view.slice(start, start + marker.length).toUpperCase() === marker) end += marker.length;
      while (end < view.length) {
        const c = view[end]!;
        const unicode = c === "\\" ? unicodeEscape(view, end) : undefined;
        const literal = offsets[end + 1]! - offsets[end]! === 1;
        if ((!literal && /\p{Cc}/u.test(c)) ||
            (c === "%" && !percentCharacter(view, end)) ||
            (!windows && view.startsWith("\\u", end) && !unicode) ||
            (unicode && unicode.value === undefined)) {
          end = view.length;
          break;
        }
        if (c === "/" || (windows && c === "\\")) break;
        // Keep every backslash that escapes a closing quote. A run is checked once.
        if (!windows && c === "\\" && (end === start || view[end - 1] !== "\\")) {
          let quote = end + 1;
          while (view[quote] === "\\") quote++;
          if (view[quote] === '"' && offsets[quote + 1]! - offsets[quote]! === 1) break;
        }
        if (literal && (terminal.test(c) ||
            (c === "'" && before === "'" && (!view[end + 1] || /[\s\u0085",\]})]/.test(view[end + 1]!))) ||
            (/[\s\u0085]/.test(c) && absolute.test(raw.slice(offsets[end]))))) break;
        end++;
      }
      spans.set(offsets[match.index]!, [offsets[start]!, offsets[end]!]);
    }
    if (!/[\\%]/.test(view)) break;
    const { text, next } = decodeLayer(view, offsets);
    if (text === view) break;
    if (depth === 8 && /users|home/i.test(text)) return marker;
    view = text;
    offsets = next;
  }
  let result = "";
  let cursor = 0;
  for (const [start, end] of [...spans].sort(([a], [b]) => a - b).map(([, span]) => span)) {
    if (start === end || raw.slice(start, end).toUpperCase() === marker) continue;
    if (start >= cursor) result += raw.slice(cursor, start) + marker;
    cursor = Math.max(cursor, end);
  }
  return result + raw.slice(cursor);
}

export function redactUserProfilePaths(text: string) {
  return text.replace(/[^\r\n]+/g, redactLine);
}
