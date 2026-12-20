import type { TranslationProvider } from "./types";

export const translationEndpoints: Record<TranslationProvider, string> = {
  off: "",
  open_ai_compatible: "http://127.0.0.1:11434/v1/chat/completions",
  deep_l: "https://api-free.deepl.com/v2/translate",
};

export function validTranslationEndpoint(value: string) {
  if (/[\\#\s\p{Cc}]/u.test(value)) return false;
  try {
    const url = new URL(value);
    if (!url.hostname || url.username || url.password) return false;
    if (/^https:\/\/[^/]/.test(value)) return true;
    return /^http:\/\/(?:127\.0\.0\.1|localhost|\[::1\])(?::\d+)?(?:[/?]|$)/.test(value) && url.port !== "0";
  } catch {
    return false;
  }
}
