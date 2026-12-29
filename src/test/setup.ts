import "@testing-library/jest-dom/vitest";
import { cleanup } from "@testing-library/react";
import { afterEach } from "vitest";

// Node's TextEncoder can return a different realm's Uint8Array in jsdom.
// Keep the native UTF-8 bytes, but expose the same array class as FileReader clients.
if (typeof window !== "undefined" && !(new TextEncoder().encode() instanceof Uint8Array)) {
  globalThis.TextEncoder = class extends TextEncoder {
    override encode(input?: string) {
      return new Uint8Array(super.encode(input));
    }
  };
}

// jsdom は Canvas を実装していない。描画はスキップし、画面の意味は DOM 側で検証する
if (typeof HTMLCanvasElement !== "undefined") {
  HTMLCanvasElement.prototype.getContext = () => null;
}

afterEach(cleanup);
