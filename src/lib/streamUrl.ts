import { hasWhipScheme, normalizeWhipEndpoint } from "./whipUrl";
export function validStreamUrl(input: string) {
  if (hasWhipScheme(input)) return normalizeWhipEndpoint(input).ok;
  if (/[\s\p{Cc}#]/u.test(input)) return false;
  const match = /^(?:rtmps?|srt):\/\/([a-z0-9._-]+|\[[\da-f:]+\])(?::(\d+))?(?:[/?].*)?$/i.exec(input);
  if (!match || (match[2] && !(Number(match[2]) > 0 && Number(match[2]) <= 65535))) return false;
  try {
    return Boolean(new URL(input).hostname);
  } catch {
    return false;
  }
}
