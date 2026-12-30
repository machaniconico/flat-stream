import { expect, it } from "vitest";
import { redactUserProfilePaths } from "../lib/profilePaths";

it.each(["\uFEFF", "\u0085"])("recognizes %j as a profile path boundary", (space) => {
  expect(redactUserProfilePaths(`${space}/home/ren${space}/Users/kai`))
    .toBe(`${space}/home/[REDACTED]${space}/Users/[REDACTED]`);
});

// Keep these cases identical to crates/flat-core/src/privacy/profile.rs.
it.each([
  [
    String.raw`"/home/alice\uD800" ok`,
    String.raw`"/home/[REDACTED]`,
  ],
  [
    String.raw`"/home/\uD83D\u002Fsecret"`,
    String.raw`"/home/[REDACTED]`,
  ],
  [
    String.raw`"/home/alice\uDE00\uD83D/x" ok`,
    String.raw`"/home/[REDACTED]`,
  ],
  [
    String.raw`"/home/alice\uD83D\uD83D\uDE00/x" ok`,
    String.raw`"/home/[REDACTED]`,
  ],
  [
    String.raw`"/home/a\\uD800b/x" ok`,
    String.raw`"/home/[REDACTED]`,
  ],
  [
    String.raw`"C:\\Users\\alice\uD800bob\\x" ok`,
    String.raw`"C:\\Users\\[REDACTED]`,
  ],
  [
    String.raw`"/home/\uD83D\uDE00/x" ok`,
    String.raw`"/home/[REDACTED]/x" ok`,
  ],
  [
    String.raw`"/home/\ud83d\ude00\u002Fx" ok`,
    String.raw`"/home/[REDACTED]\u002Fx" ok`,
  ],
  [
    String.raw`"/home/\\uD83D\\uDE00/x" ok`,
    String.raw`"/home/[REDACTED]/x" ok`,
  ],
  [
    String.raw`"C:\\Users\\a\uD83D\uDE00b\\x" ok`,
    String.raw`"C:\\Users\\[REDACTED]\\x" ok`,
  ],
  [
    String.raw`{"error":"path=\"/Users/bob\""}`,
    String.raw`{"error":"path=\"/Users/[REDACTED]\""}`,
  ],
  [
    String.raw`{"error":"path=\"/home/bob\", next"}`,
    String.raw`{"error":"path=\"/home/[REDACTED]\", next"}`,
  ],
  [
    String.raw`{"error":"{\"path\":\"\\\"/Users/bob\\\"\"}"}`,
    String.raw`{"error":"{\"path\":\"\\\"/Users/[REDACTED]\\\"\"}"}`,
  ],
  [
    String.raw`{"error":"/Users/bob\\"}`,
    String.raw`{"error":"/Users/[REDACTED]\\"}`,
  ],
  [
    String.raw`{"error":"path=\"\/Users\/bob\""}`,
    String.raw`{"error":"path=\"\/Users\/[REDACTED]\""}`,
  ],
])("matches Rust for surrogates and escaped quotes in %s", (input, expected) => {
  const redacted = redactUserProfilePaths(input);
  expect(redacted).toBe(expected);
  expect(redactUserProfilePaths(redacted)).toBe(expected);
  if (input.startsWith("{")) expect(() => JSON.parse(redacted)).not.toThrow();
});

it("treats /Users/ inside a drive path as a Unix root, as Rust does", () => {
  expect(redactUserProfilePaths(String.raw`"C:/Users/\uD800%2Fsecret" ok`)).toBe(String.raw`"C:/Users/\[REDACTED]`);
});
