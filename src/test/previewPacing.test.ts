import { expect, it } from "vitest";
import { previewFrameDelay } from "../components/CanvasStage";

it("uses the remaining 60 fps frame budget after rendering and decoding", () => {
  expect(previewFrameDelay(0)).toBeCloseTo(16.667);
  expect(previewFrameDelay(10)).toBeCloseTo(6.667);
  expect(previewFrameDelay(-1)).toBeCloseTo(16.667);
});

it("waits 0 ms when over budget and uses the full budget when timing is invalid", () => {
  expect(previewFrameDelay(15)).toBeCloseTo(1.667);
  expect(previewFrameDelay(1000 / 60)).toBe(0);
  expect(previewFrameDelay(25)).toBe(0);
  expect(previewFrameDelay(NaN)).toBe(1000 / 60);
  expect(previewFrameDelay(Infinity)).toBe(1000 / 60);
  expect(previewFrameDelay(-Infinity)).toBe(1000 / 60);
});
